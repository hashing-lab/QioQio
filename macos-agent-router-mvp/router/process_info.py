"""Process identity helpers using public macOS interfaces.

Socket attribution is best-effort: the local TCP peer port is matched to a
process with `lsof`, then the executable path is read with `proc_pidpath`.
PID reuse is guarded by the process start timestamp.  We never inject code or
read another process's memory.
"""

from __future__ import annotations

import ctypes
import os
import plistlib
import re
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

LIBPROC = "/usr/lib/libproc.dylib"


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


def describe_pid(pid: int, *, source: str = "socket_attribution") -> ProcessInfo | None:
    if pid <= 0:
        return None
    executable = executable_path(pid)
    if not executable:
        return None
    command = command_line(pid)
    bundle = bundle_id(executable)
    signing = signing_identifier(executable)
    return ProcessInfo(
        pid=pid,
        executable=executable,
        start_time=process_start_time(pid),
        command_line=command,
        bundle_id=bundle,
        signing_identifier=signing,
        name=display_name(executable, command, bundle),
        source=source,
        confidence="best_effort",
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
    """Socket peer-port -> process attribution with a short cache."""

    def __init__(self, cache_ttl: float = 2.0):
        self.cache_ttl = cache_ttl
        self._cache: dict[int, tuple[float, ProcessInfo | None]] = {}

    def by_local_port(self, local_port: int) -> ProcessInfo | None:
        now = time.time()
        cached = self._cache.get(local_port)
        if cached and now - cached[0] < self.cache_ttl:
            return cached[1]
        pids = pids_for_local_port(local_port)
        info = describe_pid(pids[0]) if pids else None
        self._cache[local_port] = (now, info)
        return info

    def by_pid(self, pid: int, source: str = "console_launch") -> ProcessInfo | None:
        return describe_pid(pid, source=source)
