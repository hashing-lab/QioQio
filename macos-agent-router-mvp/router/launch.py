"""Console-launched agent sessions with an authoritative proxy identity.

Each launch gets a dedicated loopback proxy port.  The child (and descendants
that inherit its environment) uses that port, so any flow arriving there can be
associated with the launch session without a PID race.  The session still
records the root PID, process start time, executable identity and process tree.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from router.config import (
    atomic_write_json,
    ensure_runtime,
    launch_registry_file,
    read_json,
    router_state_file,
    runtime_dir,
)
from router.process_info import (
    bundle_id,
    descendants,
    process_start_time,
    signing_identifier,
)

SENSITIVE_ARG_NAMES = (
    "--api-key",
    "--apikey",
    "--token",
    "--password",
    "--secret",
    "--authorization",
    "--auth-token",
)
SENSITIVE_ENV_MARKERS = ("KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "AUTH")


def _free_port() -> int:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def _port_open(port: int) -> bool:
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.5):
            return True
    except OSError:
        return False


def redact_args(args: list[str]) -> list[str]:
    out: list[str] = []
    mask_next = False
    for arg in args:
        if mask_next:
            out.append("***")
            mask_next = False
            continue
        lowered = arg.lower()
        if lowered in SENSITIVE_ARG_NAMES:
            out.append(arg)
            mask_next = True
            continue
        if any(lowered.startswith(name + "=") for name in SENSITIVE_ARG_NAMES):
            out.append(arg.split("=", 1)[0] + "=***")
            continue
        if lowered.startswith("-h") or lowered == "--header":
            out.append("***" if "authorization" in lowered else arg)
            continue
        if "authorization:" in lowered:
            out.append("***")
            continue
        out.append(arg)
    return out


@dataclass
class LaunchRequest:
    executable: str
    args: list[str]
    cwd: str | None = None
    environment: dict[str, str] | None = None
    name: str = ""


class LaunchRegistry:
    def __init__(self, path: str | Path | None = None):
        self.path = Path(path) if path else launch_registry_file()
        self._lock = threading.Lock()

    def _load(self) -> list[dict[str, Any]]:
        data = read_json(self.path, [])
        return data if isinstance(data, list) else []

    def _save(self, sessions: list[dict[str, Any]]) -> None:
        atomic_write_json(self.path, sessions, mode=0o600)

    def add(self, session: dict[str, Any]) -> None:
        with self._lock:
            sessions = self._load()
            sessions = [item for item in sessions if item.get("launchSessionId") != session["launchSessionId"]]
            sessions.append(session)
            self._save(sessions)

    def update(self, session_id: str, **fields: Any) -> dict[str, Any] | None:
        with self._lock:
            sessions = self._load()
            found = None
            for item in sessions:
                if item.get("launchSessionId") == session_id:
                    item.update(fields)
                    found = item
                    break
            if found is not None:
                self._save(sessions)
            return found

    def list(self) -> list[dict[str, Any]]:
        with self._lock:
            sessions = self._load()
            changed = False
            for item in sessions:
                pid = int(item.get("rootPid") or 0)
                if item.get("status") != "running" or not pid:
                    continue
                alive = True
                try:
                    os.kill(pid, 0)
                except OSError:
                    alive = False
                if alive and item.get("processStartTime"):
                    actual = process_start_time(pid)
                    if actual and abs(float(item["processStartTime"]) - actual) > 2:
                        alive = False
                if not alive:
                    item["status"] = "exited"
                    item.setdefault("exitedAt", time.strftime("%Y-%m-%dT%H:%M:%S%z"))
                    changed = True
            if changed:
                self._save(sessions)
            return sessions

    def get(self, session_id: str) -> dict[str, Any] | None:
        for item in self.list():
            if item.get("launchSessionId") == session_id:
                return item
        return None


class AgentLaunchManager:
    def __init__(self, registry: LaunchRegistry | None = None):
        self.registry = registry or LaunchRegistry()
        self.runtime = ensure_runtime()
        self._monitors: dict[str, threading.Thread] = {}
        self._frontends: dict[str, subprocess.Popen] = {}

    def _state(self) -> dict[str, Any]:
        state = read_json(router_state_file(), {}) or {}
        if not state.get("mitmPort"):
            raise RuntimeError("router is not running; start system-proxy takeover first")
        return state

    def _frontend_env(self, state: dict[str, Any], port: int) -> dict[str, str]:
        env = os.environ.copy()
        for key in (
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
        ):
            env.pop(key, None)
        proxy = f"http://127.0.0.1:{port}"
        env.update(
            {
                "HTTP_PROXY": proxy,
                "HTTPS_PROXY": proxy,
                "ALL_PROXY": proxy,
                "http_proxy": proxy,
                "https_proxy": proxy,
                "all_proxy": proxy,
                "NO_PROXY": "localhost,127.0.0.1,::1",
                "no_proxy": "localhost,127.0.0.1,::1",
            }
        )
        ca = str(state.get("caCert") or "")
        if ca:
            env.update(
                {
                    "SSL_CERT_FILE": ca,
                    "SSL_CERT_DIR": str(Path(ca).parent),
                    "REQUESTS_CA_BUNDLE": ca,
                    "CURL_CA_BUNDLE": ca,
                    "NODE_EXTRA_CA_CERTS": ca,
                    "CODEX_CA_CERTIFICATE": ca,
                }
            )
        return env

    def launch(self, request: LaunchRequest) -> dict[str, Any]:
        state = self._state()
        executable = request.executable
        if "/" not in executable:
            resolved = shutil.which(executable)
            if not resolved:
                raise FileNotFoundError(executable)
            executable = resolved
        executable = str(Path(executable).expanduser().resolve())
        if not os.path.exists(executable):
            raise FileNotFoundError(executable)
        session_id = "launch-" + time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6]
        launch_dir = self.runtime / "launch" / session_id
        launch_dir.mkdir(parents=True, exist_ok=True)
        port = _free_port()
        token = str(state.get("tokenFile") or "")
        registry = str(state.get("registryFile") or "")
        policy = str(state.get("policyFile") or "")
        upstream = str(state.get("upstream") or "")
        mitm_port = int(state.get("mitmPort") or 18081)
        discovery = str(self.runtime / "state" / "discovery.jsonl")
        frontend_log = launch_dir / "frontend.jsonl"
        argv = [
            sys.executable,
            "-m",
            "router.frontend",
            "--listen-host",
            "127.0.0.1",
            "--listen-port",
            str(port),
            "--mitm-port",
            str(mitm_port),
            "--upstream",
            upstream,
            "--token-file",
            token,
            "--registry",
            registry,
            "--policy",
            policy,
            "--log",
            str(frontend_log),
            "--discovery",
            discovery,
            "--launch-session-id",
            session_id,
            "--launch-executable",
            executable,
            "--launch-name",
            request.name or Path(executable).name,
            "--launch-registry",
            str(self.registry.path),
        ]
        frontend = subprocess.Popen(
            argv,
            cwd=str(Path(__file__).resolve().parents[1]),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        deadline = time.time() + 8
        while time.time() < deadline and not _port_open(port):
            if frontend.poll() is not None:
                raise RuntimeError("dedicated frontend exited during startup")
            time.sleep(0.05)
        if not _port_open(port):
            frontend.terminate()
            raise RuntimeError("dedicated frontend did not become ready")

        env = self._frontend_env(state, port)
        if request.environment:
            # Values are never written to the launch record; explicit
            # environment overrides are allowed (tests need dummy keys).
            env.update(request.environment)
        env["AGENT_ROUTER_LAUNCH_SESSION_ID"] = session_id
        argv_child = [executable, *request.args]
        cwd = str(Path(request.cwd).expanduser().resolve()) if request.cwd else os.getcwd()
        stdout_path = launch_dir / "stdout.log"
        stdout = stdout_path.open("w", encoding="utf-8")
        process = subprocess.Popen(
            argv_child,
            cwd=cwd,
            env=env,
            stdout=stdout,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            text=True,
        )
        started_at = time.time()
        session = {
            "launchSessionId": session_id,
            "rootPid": process.pid,
            "processStartTime": process_start_time(process.pid),
            "executablePath": executable,
            "name": request.name or Path(executable).name,
            "bundleId": bundle_id(executable) or None,
            "signingIdentifier": signing_identifier(executable) or None,
            "args": redact_args(request.args),
            "cwd": cwd,
            "proxyPort": port,
            "frontendPid": frontend.pid,
            "mitmPort": mitm_port,
            "startedAt": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(started_at)),
            "status": "running",
            "source": "console_launch",
            "confidence": "authoritative",
            "envProxy": f"http://127.0.0.1:{port}",
            "stdoutLog": str(stdout_path),
            "frontendLog": str(frontend_log),
        }
        self.registry.add(session)
        self._frontends[session_id] = frontend

        def monitor() -> None:
            seen_children: list[int] = []
            while process.poll() is None:
                current = descendants(process.pid)
                if current != seen_children:
                    seen_children = current
                    self.registry.update(session_id, descendants=seen_children)
                time.sleep(0.25)
            code = process.wait()
            children = seen_children or descendants(process.pid)
            time.sleep(0.5)
            self.registry.update(
                session_id,
                status="exited",
                exitCode=code,
                exitedAt=time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime()),
                descendants=children,
            )
            try:
                frontend.terminate()
                frontend.wait(timeout=5)
            except (OSError, subprocess.TimeoutExpired):
                try:
                    frontend.kill()
                except OSError:
                    pass
            self._frontends.pop(session_id, None)
            stdout.close()

        thread = threading.Thread(target=monitor, name=f"launch-monitor-{session_id}", daemon=True)
        self._monitors[session_id] = thread
        thread.start()
        return session

    def stop(self, session_id: str) -> dict[str, Any] | None:
        session = self.registry.get(session_id)
        if not session:
            return None
        pid = int(session.get("rootPid") or 0)
        if pid and self._pid_alive(pid):
            try:
                os.killpg(os.getpgid(pid), signal.SIGTERM)
            except OSError:
                try:
                    os.kill(pid, signal.SIGTERM)
                except OSError:
                    pass
            deadline = time.time() + 5
            while time.time() < deadline and self._pid_alive(pid):
                time.sleep(0.1)
            if self._pid_alive(pid):
                try:
                    os.killpg(os.getpgid(pid), signal.SIGKILL)
                except OSError:
                    pass
        frontend_pid = int(session.get("frontendPid") or 0)
        if frontend_pid:
            try:
                os.kill(frontend_pid, signal.SIGTERM)
            except OSError:
                pass
        return self.registry.update(session_id, status="stopped", stoppedAt=time.strftime("%Y-%m-%dT%H:%M:%S%z"))

    @staticmethod
    def _pid_alive(pid: int) -> bool:
        try:
            os.kill(pid, 0)
            return True
        except OSError:
            return False

    def shutdown_all(self) -> None:
        for session_id, frontend in list(self._frontends.items()):
            try:
                frontend.terminate()
                frontend.wait(timeout=3)
            except (OSError, subprocess.TimeoutExpired):
                try:
                    frontend.kill()
                except OSError:
                    pass
            self._frontends.pop(session_id, None)

    def sessions(self) -> list[dict[str, Any]]:
        return self.registry.list()

    def session(self, session_id: str) -> dict[str, Any] | None:
        return self.registry.get(session_id)
