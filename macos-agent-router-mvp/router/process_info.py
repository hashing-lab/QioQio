"""Process identity helpers using public macOS interfaces.

Socket attribution is best-effort: the local TCP peer port is matched to a
process with `lsof`, then the executable path is read with `proc_pidpath`.
PID reuse is guarded by the process start timestamp.  We never inject code or
read another process's memory.

Stage 6 (process discovery):

* ``script_from_command`` separates interpreter-run scripts (python3 a.py vs
  python3 b.py) so they never merge into one agent merely because they share
  an interpreter binary.
* ``verify_process`` is the explicit PID-reuse guard: a recorded
  (pid, start_time) pair is re-checked before it is trusted.
* ``ProcessAttributor`` downgrades confidence to ``unknown`` when several
  processes hold the same local port (shared connection), and drops cached
  attributions whose process has exited.
* User-Agent or any other HTTP header is never consulted: identity comes only
  from socket metadata, ``proc_pidpath``, ``ps``, bundle metadata and
  codesign identifiers.
"""

from __future__ import annotations

import ctypes
import os
import plistlib
import re
import shlex
import subprocess
import time
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

LIBPROC = "/usr/lib/libproc.dylib"

# Identity sources (stage-6 task A).  ``network_extension`` covers the
# transparent-proxy / local-capture path, which can only provide PID/path
# metadata - it must never be labeled authoritative (ARCH §4).
KNOWN_SOURCES = (
    "console_launch",
    "cli_wrapper",
    "network_extension",
    "socket_attribution",
    "manual",
    "unknown",
)


@dataclass(frozen=True)
class ProcessInfo:
    pid: int
    executable: str
    start_time: float | None = None
    command_line: str = ""
    bundle_id: str = ""
    signing_identifier: str = ""
    name: str = ""
    source: str = "socket_attribution"
    confidence: str = "best_effort"
    script_path: str = ""
    note: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "pid": self.pid,
            "executablePath": self.executable,
            "processStartTime": self.start_time,
            "bundleId": self.bundle_id or None,
            "signingIdentifier": self.signing_identifier or None,
            "name": self.name,
            "source": self.source,
            "confidence": self.confidence,
            "scriptPath": self.script_path or None,
            "note": self.note or None,
        }


def _libproc():
    try:
        return ctypes.CDLL(LIBPROC)
    except OSError:
        return None


_LIBPROC = _libproc()
_CODE_SIGN_CACHE: dict[tuple[str, float], str] = {}
_BUNDLE_CACHE: dict[tuple[str, float], str] = {}


def executable_path(pid: int) -> str:
    if pid <= 0:
        return ""
    if _LIBPROC is not None:
        try:
            buffer = ctypes.create_string_buffer(4096)
            result = _LIBPROC.proc_pidpath(pid, buffer, 4096)
            if result > 0:
                return buffer.value.decode("utf-8", "replace")
        except (OSError, ValueError):
            pass
    try:
        completed = subprocess.run(
            ["ps", "-p", str(pid), "-o", "comm="],
            capture_output=True,
            text=True,
            timeout=2,
        )
        return completed.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return ""


def command_line(pid: int) -> str:
    try:
        completed = subprocess.run(
            ["ps", "-p", str(pid), "-o", "args="],
            capture_output=True,
            text=True,
            timeout=2,
        )
        return completed.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return ""


def process_start_time(pid: int) -> float | None:
    try:
        completed = subprocess.run(
            ["ps", "-p", str(pid), "-o", "lstart="],
            capture_output=True,
            text=True,
            timeout=2,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    text = completed.stdout.strip()
    if not text:
        return None
    try:
        from datetime import datetime

        return datetime.strptime(text, "%a %b %d %H:%M:%S %Y").timestamp()
    except ValueError:
        return None


def _app_bundle(executable: str) -> Path | None:
    marker = ".app/Contents/MacOS/"
    index = executable.find(marker)
    if index == -1:
        return None
    return Path(executable[: index + 4])


def bundle_id(executable: str) -> str:
    bundle = _app_bundle(executable)
    if bundle is None:
        return ""
    try:
        mtime = bundle.stat().st_mtime
    except OSError:
        return ""
    key = (str(bundle), mtime)
    if key in _BUNDLE_CACHE:
        return _BUNDLE_CACHE[key]
    value = ""
    info = bundle / "Contents" / "Info.plist"
    try:
        with info.open("rb") as handle:
            data = plistlib.load(handle)
        value = str(data.get("CFBundleIdentifier") or "")
    except (OSError, plistlib.InvalidFileException, ValueError):
        value = ""
    _BUNDLE_CACHE[key] = value
    return value


def signing_identifier(executable: str) -> str:
    if not executable or not os.path.exists(executable):
        return ""
    try:
        mtime = os.stat(executable).st_mtime
    except OSError:
        return ""
    key = (executable, mtime)
    if key in _CODE_SIGN_CACHE:
        return _CODE_SIGN_CACHE[key]
    value = ""
    try:
        completed = subprocess.run(
            ["codesign", "-d", "--verbose=4", executable],
            capture_output=True,
            text=True,
            timeout=5,
        )
        for line in completed.stderr.splitlines():
            if line.startswith("Identifier="):
                value = line.split("=", 1)[1].strip()
                break
    except (OSError, subprocess.TimeoutExpired):
        value = ""
    _CODE_SIGN_CACHE[key] = value
    return value


def display_name(executable: str, command: str, bundle: str) -> str:
    if bundle:
        return bundle.rsplit(".", 1)[-1] or bundle
    if command:
        parts = command.split()
        # Prefer a script path for interpreter-launched agents.
        for part in parts[1:4]:
            if part.endswith((".py", ".js", ".ts", ".mjs", ".cjs", ".sh")) and "/" in part:
                return os.path.basename(part)
        if parts:
            return os.path.basename(parts[0])
    return os.path.basename(executable) if executable else "unknown"


# Interpreter basenames whose command line may carry a script path (stage-6
# task B).  Kept conservative on purpose: a false "script" match would split
# one agent into several stable keys.
_SCRIPT_EXTENSIONS = (
    ".py",
    ".js",
    ".mjs",
    ".cjs",
    ".ts",
    ".mts",
    ".cts",
    ".rb",
    ".pl",
    ".php",
    ".sh",
    ".bash",
    ".zsh",
    ".applescript",
    ".scpt",
)
_SHELL_BASENAMES = {"bash", "sh", "zsh", "fish", "tclsh", "osascript", "pwsh", "csh", "tcsh"}


def _is_interpreter(basename: str) -> bool:
    lowered = basename.lower()
    if lowered in _SHELL_BASENAMES:
        return True
    return lowered.startswith(
        ("python", "node", "deno", "bun", "ruby", "perl", "php", "jupyter", "uvicorn")
    )


def script_from_command(command: str) -> str:
    """Return the script path an interpreter was started with, if any.

    ``python3 -u /opt/agent.py --x`` -> ``/opt/agent.py``.  ``python3 -c '…'``,
    ``python3 -m pkg`` or non-interpreter command lines return ``""``.  Only
    tokens that look like script paths (known extension and either an absolute
    path or an existing relative file) qualify.
    """
    if not command:
        return ""
    try:
        parts = shlex.split(command)
    except ValueError:
        parts = command.split()
    if not parts or not _is_interpreter(os.path.basename(parts[0])):
        return ""
    for token in parts[1:]:
        if token.startswith("-"):
            continue
        if not token.lower().endswith(_SCRIPT_EXTENSIONS):
            continue
        if "/" not in token and not os.path.isfile(token):
            continue
        return token
    return ""


def pid_alive(pid: int | None) -> bool:
    """Cheap liveness probe (no subprocess); PermissionError means it exists."""
    if not pid or pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    return True


def verify_process(
    pid: int | None,
    expected_start_time: float | None,
    *,
    tolerance: float = 2.0,
) -> str:
    """PID-reuse guard: re-check a recorded (pid, start_time) identity.

    Returns ``match`` (same live process), ``exited`` (no such process),
    ``reused`` (the PID now belongs to a different process) or ``unverified``
    (start time unknown/not readable - never treated as a positive match).
    """
    if not pid or pid <= 0:
        return "unverified"
    if not pid_alive(pid):
        return "exited"
    if expected_start_time is None:
        return "unverified"
    current = process_start_time(pid)
    if current is None:
        return "unverified"
    if abs(current - float(expected_start_time)) <= tolerance:
        return "match"
    return "reused"


def describe_pid(pid: int, *, source: str = "socket_attribution") -> ProcessInfo | None:
    if pid <= 0:
        return None
    executable = executable_path(pid)
    if not executable:
        return None
    command = command_line(pid)
    bundle = bundle_id(executable)
    signing = signing_identifier(executable)
    script = script_from_command(command)
    # Metadata-only sources can never claim authoritative confidence: the
    # network-extension path provides PID/path at best (ARCH §4).
    confidence = "best_effort"
    if source not in KNOWN_SOURCES:
        source = "unknown"
    return ProcessInfo(
        pid=pid,
        executable=executable,
        start_time=process_start_time(pid),
        command_line=command,
        bundle_id=bundle,
        signing_identifier=signing,
        name=display_name(executable, command, bundle),
        source=source,
        confidence=confidence,
        script_path=script,
    )


def _parse_lsof_pids(output: str, local_port: int) -> list[int]:
    """Return PIDs whose socket's *local* port is local_port."""
    current_pid = 0
    result: list[int] = []
    for line in output.splitlines():
        if line.startswith("p"):
            try:
                current_pid = int(line[1:])
            except ValueError:
                current_pid = 0
        elif line.startswith("n") and current_pid:
            name = line[1:]
            # n127.0.0.1:50099->127.0.0.1:50098
            # n[::1]:50099->[::1]:50098
            match = re.match(r"^(\[[^\]]+\]|[^:]+):(\d+)->", name)
            if match and int(match.group(2)) == local_port and current_pid not in result:
                result.append(current_pid)
    return result


def pids_for_local_port(local_port: int, timeout: float = 3.0) -> list[int]:
    if local_port <= 0:
        return []
    try:
        completed = subprocess.run(
            [
                "lsof",
                "-nP",
                f"-iTCP:{local_port}",
                "-sTCP:ESTABLISHED",
                "-F",
                "pcn",
            ],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired):
        return []
    return _parse_lsof_pids(completed.stdout, local_port)


def descendants(root_pid: int) -> list[int]:
    """Best-effort process tree snapshot (PPID graph)."""
    try:
        completed = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,lstart="],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.TimeoutExpired):
        return []
    children: dict[int, list[int]] = {}
    for line in completed.stdout.splitlines():
        parts = line.split(None, 2)
        if len(parts) < 2:
            continue
        try:
            pid, ppid = int(parts[0]), int(parts[1])
        except ValueError:
            continue
        children.setdefault(ppid, []).append(pid)
    found: list[int] = []
    stack = list(children.get(root_pid, []))
    while stack:
        pid = stack.pop()
        if pid in found:
            continue
        found.append(pid)
        stack.extend(children.get(pid, []))
    return found


class ProcessAttributor:
    """Socket peer-port -> process attribution with a short cache.

    Stage 6 honesty rules:

    * If several processes hold the same local port (shared connection:
      browser helpers, daemons, proxy chains) the attribution is not unique -
      confidence degrades to ``unknown`` instead of silently taking the first
      PID (task F: shared connection confidence downgrade).
    * A cached entry whose process has exited is dropped and re-resolved, so a
      closed short-lived connection cannot inherit a dead PID (race window).
    """

    def __init__(self, cache_ttl: float = 2.0):
        self.cache_ttl = cache_ttl
        self._cache: dict[int, tuple[float, ProcessInfo | None]] = {}

    def by_local_port(self, local_port: int) -> ProcessInfo | None:
        now = time.time()
        cached = self._cache.get(local_port)
        if cached and now - cached[0] < self.cache_ttl:
            info = cached[1]
            if info is None or info.pid <= 0 or pid_alive(info.pid):
                return info
            # Cached process died: fall through and re-resolve.
        pids = pids_for_local_port(local_port)
        if not pids:
            info = None
        elif len(pids) == 1:
            info = describe_pid(pids[0])
        else:
            info = describe_pid(pids[0])
            if info is not None:
                info = replace(
                    info,
                    confidence="unknown",
                    note=(
                        f"shared_connection:{len(pids)} processes hold local port "
                        f"{local_port}; attribution is not unique"
                    ),
                )
        self._cache[local_port] = (now, info)
        return info

    def by_pid(self, pid: int, source: str = "console_launch") -> ProcessInfo | None:
        return describe_pid(pid, source=source)
