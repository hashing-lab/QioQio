"""Console-launched agent sessions with an authoritative proxy identity.

Each launch gets a dedicated loopback proxy port.  The child (and descendants
that inherit its environment) uses that port, so any flow arriving there can be
associated with the launch session without a PID race.  The session still
records the root PID, process start time, executable identity and process tree.

Stage 3 additions (docs/implementation/00-port-map.md §5 and
prompts/04_STAGE_3_AGENT_LAUNCH_AND_CLI.md):

  * dedicated ports come from the controlled launch pool (default
    18100-18199) instead of an unpredictable ephemeral port; the ephemeral
    fallback stays available and is flagged on the session record;
  * every session carries a per-session secret (0600 file).  Flows that
    present the secret on the dedicated entry prove they inherited the
    session environment (authoritative); flows without it are downgraded to
    best_effort so another local process cannot borrow the identity.  If the
    secret file itself is unreadable at frontend startup, the dedicated
    frontend refuses to start instead of silently serving an unguarded
    "authoritative" entry;
  * proxy environment injection preserves the user's existing NO_PROXY
    entries (merged, never dropped) and no longer sets ALL_PROXY by default;
  * ``attach_stdio`` launches keep the child's stdin/stdout/stderr/TTY and
    exit code intact for CLI-wrapper (PATH shim) use;
  * lifecycle events are recorded in an in-process ring so the control layer
    can stream session events, and orphaned session frontends are reaped.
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
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

from router.config import (
    PortsConfig,
    atomic_write_json,
    ensure_runtime,
    launch_registry_file,
    load_qioqio_config,
    read_json,
    router_state_file,
    runtime_dir,
    write_text_private,
)
from router.process_info import (
    bundle_id,
    command_line,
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

# Every value a session may legally report as its ingress source.
LAUNCH_SOURCES = ("console_launch", "cli_wrapper")

# Proxy variables we manage for launched children.  Both cases are handled:
# most POSIX tools read the lowercase spellings, many GUI/Node tools the
# uppercase ones.
PROXY_ENV_KEYS = (
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
)

# QioQio's own endpoints are loopback services; a child must never route them
# through its dedicated proxy entry (proxy recursion guard, task C).
REQUIRED_NO_PROXY_ENTRIES = ("localhost", "127.0.0.1", "::1")

DEFAULT_LAUNCH_POOL: tuple[int, int] = (18100, 18199)


class LaunchError(RuntimeError):
    """Raised when a launch request cannot be satisfied honestly."""


class LaunchPoolExhausted(LaunchError):
    """No port is available from the controlled launch pool."""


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


def _port_bindable(port: int) -> bool:
    """True when nothing is listening on 127.0.0.1:<port> right now."""
    sock = socket.socket()
    try:
        sock.bind(("127.0.0.1", port))
        return True
    except OSError:
        return False
    finally:
        sock.close()


def allocate_launch_port(
    pool: tuple[int, int] | None = None,
    *,
    allow_ephemeral_fallback: bool = True,
) -> tuple[int, str]:
    """Allocate a dedicated loopback port for one session.

    Sequential scan over the controlled pool (00-port-map.md §5) with
    conflict skip.  When the pool is full an ephemeral port is returned and
    the caller must flag ``portSource="ephemeral"`` on the session; with
    ``allow_ephemeral_fallback=False`` pool exhaustion raises
    ``LaunchPoolExhausted`` instead (control API maps it to 409
    ``launch_pool_exhausted``).
    """

    low, high = pool if pool else DEFAULT_LAUNCH_POOL
    low, high = int(low), int(high)
    for port in range(low, high + 1):
        if _port_bindable(port):
            return port, "pool"
    if allow_ephemeral_fallback:
        return _free_port(), "ephemeral"
    raise LaunchPoolExhausted(
        f"launch pool [{low},{high}] exhausted and ephemeral fallback disabled"
    )


def merge_no_proxy(*values: str | None) -> str:
    """Merge NO_PROXY candidates, keeping every user entry verbatim.

    User entries keep their original spelling and relative order; the
    mandatory loopback entries are appended once.  Matching is
    case-insensitive for dedup only.
    """

    seen: set[str] = set()
    merged: list[str] = []
    for value in values:
        for entry in (value or "").split(","):
            entry = entry.strip()
            if not entry:
                continue
            key = entry.lower()
            if key in seen:
                continue
            seen.add(key)
            merged.append(entry)
    return ",".join(merged)


def proxy_url(port: int, secret: str = "") -> str:
    """The proxy URL injected into the child environment.

    With a session secret the URL carries it as userinfo so HTTP clients that
    support proxy credentials send ``Proxy-Authorization`` automatically
    (proving session provenance on the dedicated entry).
    """

    if secret:
        return f"http://qioqio-session:{secret}@127.0.0.1:{port}"
    return f"http://127.0.0.1:{port}"


def build_child_env(
    base_env: dict[str, str],
    url: str,
    *,
    secret: str = "",
    ca_cert: str = "",
    session_id: str = "",
    all_proxy: bool = False,
) -> dict[str, str]:
    """Environment for a launched child (task C of the stage book).

    * ``HTTP_PROXY``/``HTTPS_PROXY`` in both cases point at the session's
      dedicated entry; ``ALL_PROXY`` is opt-in only (some tools misread it as
      a SOCKS endpoint, and no current client needs it).
    * ``NO_PROXY``/``no_proxy`` keep every entry the user already had and add
      the loopback entries that keep QioQio's own endpoints out of the proxy
      (recursion guard).  Nothing is silently removed.
    * TLS trust is only ever *added* via well-known client CA variables; a
      launch never disables certificate verification.
    """

    env = dict(base_env)
    user_no_proxy = (base_env.get("NO_PROXY") or "", base_env.get("no_proxy") or "")
    for key in PROXY_ENV_KEYS:
        env.pop(key, None)
    env["HTTP_PROXY"] = url
    env["http_proxy"] = url
    env["HTTPS_PROXY"] = url
    env["https_proxy"] = url
    if all_proxy:
        env["ALL_PROXY"] = url
        env["all_proxy"] = url
    no_proxy = merge_no_proxy(*user_no_proxy, *REQUIRED_NO_PROXY_ENTRIES)
    env["NO_PROXY"] = no_proxy
    env["no_proxy"] = no_proxy
    if session_id:
        env["AGENT_ROUTER_LAUNCH_SESSION_ID"] = session_id
        env["QIOQIO_SESSION_ID"] = session_id
    if secret:
        env["QIOQIO_SESSION_SECRET"] = secret
    ca = str(ca_cert or "")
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


def _path_arg_is_sensitive(arg: str) -> bool:
    """True for path-like arguments whose file name carries a secret marker
    (key/token/secret/password/credential/auth).  Plain project paths stay
    visible — only path-based *secrets* are masked (stage task A)."""

    if "/" not in arg and "\\" not in arg:
        return False
    name = arg.rstrip("/").rsplit("/", 1)[-1]
    upper = name.upper()
    return any(marker in upper for marker in SENSITIVE_ENV_MARKERS)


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
        if _path_arg_is_sensitive(arg):
            out.append(arg.rsplit("/", 1)[0] + "/***" if "/" in arg else "***")
            continue
        out.append(arg)
    return out


@dataclass
class LaunchRequest:
    executable: str
    args: list[str] = field(default_factory=list)
    cwd: str | None = None
    environment: dict[str, str] | None = None
    name: str = ""
    # ``cli_wrapper`` marks PATH-shim / explicit `qioqio launch --agent`
    # launches; console and API launches stay ``console_launch``.
    source: str = "console_launch"
    # attach_stdio keeps the child's stdio/TTY and exit code intact (used by
    # the interactive CLI wrapper).  Detached launches log stdout to the
    # session directory as before.
    attach_stdio: bool = False
    # ALL_PROXY is opt-in: only set when the caller knows the client honors
    # it as an HTTP proxy (never a silent SOCKS declaration).
    all_proxy: bool = False


class LaunchEventLog:
    """In-process lifecycle event ring (RuntimeEvent-shaped records).

    The control layer can expose ``recent_events`` over HTTP and attach
    ``subscribe`` callbacks when the SSE pipeline lands (contract §3.12).
    """

    def __init__(self, maxlen: int = 500):
        self._events: deque[dict[str, Any]] = deque(maxlen=maxlen)
        self._cond = threading.Condition()
        self._subscribers: list[Callable[[dict[str, Any]], None]] = []

    def record(self, event_type: str, launch_session_id: str | None = None, **payload: Any) -> dict[str, Any]:
        event = {
            "id": "evt-" + uuid.uuid4().hex[:12],
            "at": time.time(),
            "type": event_type,
            "source": "launch",
            "launchSessionId": launch_session_id,
            "observation": "observed",
            "payload": payload,
        }
        with self._cond:
            self._events.append(event)
            self._cond.notify_all()
        for callback in list(self._subscribers):
            try:
                callback(event)
            except Exception:  # noqa: BLE001 - subscriber errors must not break the monitor
                pass
        return event

    def recent(self, launch_session_id: str | None = None, limit: int = 200) -> list[dict[str, Any]]:
        with self._cond:
            items = list(self._events)
        if launch_session_id is not None:
            items = [item for item in items if item.get("launchSessionId") == launch_session_id]
        return items[-max(1, int(limit)):]

    def subscribe(self, callback: Callable[[dict[str, Any]], None]) -> Callable[[], None]:
        self._subscribers.append(callback)

        def unsubscribe() -> None:
            try:
                self._subscribers.remove(callback)
            except ValueError:
                pass

        return unsubscribe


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
                    item.setdefault("stoppedAt", item["exitedAt"])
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
    def __init__(
        self,
        registry: LaunchRegistry | None = None,
        *,
        pool: tuple[int, int] | None = None,
        allow_ephemeral_fallback: bool = True,
        reap_orphans: bool = True,
    ):
        self.registry = registry or LaunchRegistry()
        self.runtime = ensure_runtime()
        self._monitors: dict[str, threading.Thread] = {}
        self._frontends: dict[str, subprocess.Popen] = {}
        self.pool = pool if pool is not None else self._config_pool()
        self.allow_ephemeral_fallback = allow_ephemeral_fallback
        self.events = LaunchEventLog()
        self._last_reap = time.time()
        if reap_orphans:
            try:
                self.reap_orphans()
            except Exception:  # noqa: BLE001 - janitor must never break startup
                pass

    # -- configuration ----------------------------------------------------

    @staticmethod
    def _config_pool() -> tuple[int, int]:
        """Launch pool from the product config (isolated in tests via
        ``QIOQIO_APP_SUPPORT``); falls back to the port-map default."""
        try:
            config, _notes = load_qioqio_config()
            return config.ports.launch_pool
        except Exception:  # noqa: BLE001
            return DEFAULT_LAUNCH_POOL

    @staticmethod
    def _reserved_service_ports() -> str:
        """Gateway/control/socks ports for the session frontend's loop guard."""
        try:
            config, _notes = load_qioqio_config()
            ports: PortsConfig = config.ports
        except Exception:  # noqa: BLE001
            ports = PortsConfig()
        return ",".join(str(port) for port in (ports.gateway, ports.control, ports.socks))

    # -- discovery --------------------------------------------------------

    @staticmethod
    def discover(name: str) -> str:
        """Resolve an agent name to the real executable.

        Delegates to the shim module so PATH-shim entries are excluded and
        Homebrew/npm symlinks resolved to the real binary (stage task D).
        """

        from router.shim import resolve_real_command

        return resolve_real_command(name)

    # -- state / env ------------------------------------------------------

    def _state(self) -> dict[str, Any]:
        state = read_json(router_state_file(), {}) or {}
        if not state.get("mitmPort"):
            raise LaunchError("router is not running; start system-proxy takeover first")
        return state

    def _frontend_env(
        self,
        state: dict[str, Any],
        port: int,
        *,
        secret: str = "",
        session_id: str = "",
        all_proxy: bool = False,
    ) -> dict[str, str]:
        return build_child_env(
            dict(os.environ),
            proxy_url(port, secret),
            secret=secret,
            ca_cert=str(state.get("caCert") or ""),
            session_id=session_id,
            all_proxy=all_proxy,
        )

    # -- launch -----------------------------------------------------------

    _REAP_INTERVAL = 60.0

    def _reap_if_due(self) -> None:
        """Throttled orphan sweep before each launch (NET-5).

        The session frontend of a PATH-shim/attach-stdio launch is owned by
        the CLI process that started it; if that process is SIGKILLed nobody
        terminates the frontend until the next daemon restart.  Reaping here
        (once a minute at most, so the ps scans stay bounded) frees its pool
        port and closes the session record before a new port is allocated.
        """
        now = time.time()
        if now - self._last_reap < self._REAP_INTERVAL:
            return
        self._last_reap = now
        try:
            self.reap_orphans()
        except Exception:  # noqa: BLE001 - janitor must never break launch
            pass

    def launch(self, request: LaunchRequest) -> dict[str, Any]:
        # Free orphaned session frontends first so the pool (and the registry)
        # reflect reality before a port is allocated.
        self._reap_if_due()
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
        source = request.source if request.source in LAUNCH_SOURCES else "console_launch"
        session_id = "launch-" + time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6]
        launch_dir = self.runtime / "launch" / session_id
        launch_dir.mkdir(parents=True, exist_ok=True)
        # 0700 regardless of umask: the directory holds the session secret,
        # the agent's own stdout and the frontend log — no other local user
        # should be able to list it (PRIVACY: least exposure).
        try:
            os.chmod(launch_dir, 0o700)
        except OSError:
            pass
        port, port_source = allocate_launch_port(
            self.pool, allow_ephemeral_fallback=self.allow_ephemeral_fallback
        )
        # Per-session secret: proves a connection inherited this session's
        # environment.  Stored 0600 next to the session logs, never in the
        # registry, never in argv (argv is world-readable via ps).
        secret = uuid.uuid4().hex + uuid.uuid4().hex
        secret_file = launch_dir / "session-secret"
        write_text_private(secret_file, secret + "\n")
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
            "--session-secret-file",
            str(secret_file),
            # Loop guard: a child CONNECTing to QioQio's own service ports
            # through its dedicated entry is refused like any proxy loop.
            "--reserved-ports",
            self._reserved_service_ports(),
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

        env = self._frontend_env(
            state, port, secret=secret, session_id=session_id, all_proxy=request.all_proxy
        )
        if request.environment:
            # Values are never written to the launch record; explicit
            # environment overrides are allowed (tests need dummy keys).
            env.update(request.environment)
        argv_child = [executable, *request.args]
        cwd = str(Path(request.cwd).expanduser().resolve()) if request.cwd else os.getcwd()
        if request.attach_stdio:
            # Interactive wrapper: the child owns the terminal.  stdin and
            # stdout/stderr are inherited and the child stays in this
            # process group so Ctrl-C reaches it directly.
            stdout_handle: Any = None
            stdout_path = None
            process = subprocess.Popen(
                argv_child,
                cwd=cwd,
                env=env,
                stdin=None,
                stdout=None,
                stderr=None,
                start_new_session=False,
            )
        else:
            stdout_path = launch_dir / "stdout.log"
            stdout_handle = stdout_path.open("w", encoding="utf-8")
            process = subprocess.Popen(
                argv_child,
                cwd=cwd,
                env=env,
                stdout=stdout_handle,
                stderr=subprocess.STDOUT,
                start_new_session=True,
                text=True,
            )
        started_at = time.time()
        started_stamp = time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(started_at))
        session = {
            # Canonical alias (contract §1.4); launchSessionId stays the
            # legacy key so existing consumers keep working.
            "id": session_id,
            "launchSessionId": session_id,
            "rootPid": process.pid,
            "processStartTime": process_start_time(process.pid),
            "executablePath": executable,
            "executable": executable,
            "name": request.name or Path(executable).name,
            "bundleId": bundle_id(executable) or None,
            "signingIdentifier": signing_identifier(executable) or None,
            "args": redact_args(list(request.args)),
            "cwd": cwd,
            "proxyPort": port,
            "portSource": port_source,
            "frontendPid": frontend.pid,
            "frontendStartTime": process_start_time(frontend.pid),
            "mitmPort": mitm_port,
            "startedAt": started_stamp,
            "status": "running",
            "source": source,
            "ingressSource": source,
            "confidence": "authoritative",
            # Contract §1.4 LaunchSession.descendants; the monitor keeps it
            # updated while the session runs.
            "descendants": [],
            "envProxy": f"http://127.0.0.1:{port}",
            "secretFile": str(secret_file),
            "stdoutLog": str(stdout_path) if stdout_path else None,
            "frontendLog": str(frontend_log),
            "attachStdio": bool(request.attach_stdio),
        }
        self.registry.add(session)
        self._frontends[session_id] = frontend
        self.events.record(
            "session.launched",
            session_id,
            name=session["name"],
            proxyPort=port,
            portSource=port_source,
            source=source,
        )
        if port_source == "ephemeral":
            self.events.record(
                "port.ephemeral_fallback",
                session_id,
                proxyPort=port,
                detail="launch pool exhausted; ephemeral port allocated",
            )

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
            exited_at = time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime())
            self.registry.update(
                session_id,
                status="exited",
                exitCode=code,
                exitedAt=exited_at,
                stoppedAt=exited_at,
                descendants=children,
            )
            self.events.record(
                "session.exited", session_id, exitCode=code, descendants=len(children)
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
            if stdout_handle is not None:
                stdout_handle.close()

        thread = threading.Thread(target=monitor, name=f"launch-monitor-{session_id}", daemon=True)
        self._monitors[session_id] = thread
        thread.start()
        return session

    # -- stop / reap ------------------------------------------------------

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
        stopped_at = time.strftime("%Y-%m-%dT%H:%M:%S%z")
        updated = self.registry.update(
            session_id, status="stopped", stoppedAt=stopped_at, exitedAt=stopped_at
        )
        self.events.record("session.stopped", session_id)
        return updated

    @staticmethod
    def _pid_alive(pid: int) -> bool:
        try:
            os.kill(pid, 0)
            return True
        except OSError:
            return False

    @staticmethod
    def _frontend_is_ours(pid: int, session_id: str) -> bool:
        """True when the process still looks like this session's frontend.

        PID reuse protection: the argv recorded in `ps` must mention the
        session id before we ever send it a signal.
        """

        try:
            argv_line = command_line(pid)
        except Exception:  # noqa: BLE001
            return False
        return session_id in (argv_line or "") and "router.frontend" in (argv_line or "")

    def reap_orphans(self) -> list[str]:
        """Close out sessions whose root process is already gone.

        Handles daemon restarts: the previous life's monitor threads died
        with it, so exited sessions keep `status=running` and their dedicated
        frontend would leak (holding its proxy port and registry identity).
        The orphan frontend is only signalled after the argv check confirms
        it is really ours.  Returns the reaped session ids.
        """

        reaped: list[str] = []
        # registry.list() already flips dead-root sessions to "exited"; the
        # scan therefore covers every record and cleans up the frontend of
        # sessions that just got flipped as well as ones still "running".
        for item in self.registry.list():
            session_id = str(item.get("launchSessionId") or "")
            if not session_id or session_id in self._frontends:
                continue
            frontend_pid = int(item.get("frontendPid") or 0)
            pid = int(item.get("rootPid") or 0)
            frontend_alive = bool(frontend_pid) and self._pid_alive(frontend_pid)
            if item.get("status") != "running":
                # Terminal session whose dedicated frontend survived (its
                # monitor thread died with a previous daemon life).
                if frontend_alive and self._frontend_is_ours(frontend_pid, session_id):
                    try:
                        os.kill(frontend_pid, signal.SIGTERM)
                    except OSError:
                        pass
                    self.registry.update(session_id, frontendAlive=False, reaped=True)
                    self.events.record(
                        "session.reaped", session_id, detail="orphan frontend terminated"
                    )
                    reaped.append(session_id)
                continue
            if pid and self._pid_alive(pid):
                # Root still alive but the dedicated frontend died: the
                # session lost its authoritative entry; keep it visible but
                # mark the degraded state instead of pretending all is well.
                if not frontend_alive and frontend_pid:
                    self.registry.update(session_id, frontendAlive=False)
                    self.events.record(
                        "session.degraded",
                        session_id,
                        detail="dedicated frontend died while root process is alive",
                    )
                continue
            if frontend_alive and self._frontend_is_ours(frontend_pid, session_id):
                try:
                    os.kill(frontend_pid, signal.SIGTERM)
                except OSError:
                    pass
            exited_at = time.strftime("%Y-%m-%dT%H:%M:%S%z")
            self.registry.update(
                session_id,
                status="exited",
                exitedAt=exited_at,
                stoppedAt=exited_at,
                reaped=True,
            )
            self.events.record("session.reaped", session_id, detail="root process already gone")
            reaped.append(session_id)
        return reaped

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

    # -- queries / events -------------------------------------------------

    def sessions(self) -> list[dict[str, Any]]:
        return self.registry.list()

    def session(self, session_id: str) -> dict[str, Any] | None:
        return self.registry.get(session_id)

    def session_for_port(self, port: int) -> dict[str, Any] | None:
        """Associate a connection (local proxy port) with its session."""
        for item in self.registry.list():
            try:
                if int(item.get("proxyPort") or 0) == int(port):
                    return item
            except (TypeError, ValueError):
                continue
        return None

    def recent_events(
        self, session_id: str | None = None, limit: int = 200
    ) -> list[dict[str, Any]]:
        return self.events.recent(session_id, limit=limit)

    def subscribe_events(
        self, callback: Callable[[dict[str, Any]], None]
    ) -> Callable[[], None]:
        return self.events.subscribe(callback)
