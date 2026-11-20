"""Recovery journal, stale-transaction recovery and watchdog.

The journal is written *before* any System Proxy change and fsynced.  It is the
single source of truth for rollback after a crash or system restart.

States:
  prepared  -> snapshot + journal written, proxy not changed yet
  applied   -> system proxy changed, frontend/gateway should be running
  active    -> end-to-end verification passed
  stopping  -> graceful shutdown in progress (watchdog should not race)
  restored  -> original proxy configuration restored
  external_change -> another program took ownership; never overwrite it
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

from router.config import (
    atomic_write_json,
    ensure_runtime,
    log_path,
    read_json,
    recovery_journal_file,
    router_state_file,
)
from router.system_proxy import (
    ExternalProxyChange,
    Snapshot,
    SystemProxyError,
    SystemProxyManager,
)

PHASES = (
    "prepared",
    "applied",
    "active",
    "stopping",
    "restored",
    "external_change",
    "failed",
)


def pid_alive(pid: int | None) -> bool:
    if not pid or pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def process_started_at(pid: int) -> float | None:
    """Return a stable process start timestamp for PID-reuse detection."""
    try:
        completed = subprocess.run(
            ["ps", "-p", str(pid), "-o", "lstart="],
            capture_output=True,
            text=True,
            timeout=5,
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


class RecoveryJournal:
    def __init__(self, path: str | Path | None = None):
        self.path = Path(path) if path else recovery_journal_file()

    def load(self) -> dict[str, Any] | None:
        data = read_json(self.path, None)
        return data if isinstance(data, dict) else None

    def write(self, payload: dict[str, Any]) -> None:
        atomic_write_json(self.path, payload, mode=0o600)

    def begin(
        self,
        snapshot: Snapshot,
        *,
        expected_port: int,
        listen_host: str,
        mitm_port: int,
        gateway_port: int,
        control_port: int,
        upstream: str,
        selected_services: list[str],
        owner_pid: int | None = None,
    ) -> dict[str, Any]:
        owner = int(owner_pid or os.getpid())
        payload = {
            "version": 1,
            "phase": "prepared",
            "createdAt": time.time(),
            "updatedAt": time.time(),
            "ownerPid": owner,
            "ownerStartedAt": process_started_at(owner),
            "expectedPort": expected_port,
            "listenHost": listen_host,
            "mitmPort": mitm_port,
            "gatewayPort": gateway_port,
            "controlPort": control_port,
            "upstream": upstream,
            "selectedServices": selected_services,
            "snapshot": snapshot.to_dict(),
        }
        self.write(payload)
        return payload

    def update(self, phase: str, **extra: Any) -> dict[str, Any]:
        if phase not in PHASES:
            raise ValueError(f"invalid phase: {phase}")
        payload = self.load() or {}
        payload.update(extra)
        payload["phase"] = phase
        payload["updatedAt"] = time.time()
        self.write(payload)
        return payload

    def clear(self) -> None:
        try:
            self.path.unlink()
        except FileNotFoundError:
            pass

    def is_stale(self) -> bool:
        payload = self.load()
        if not payload:
            return False
        if payload.get("phase") in ("restored", "external_change", "failed"):
            return False
        owner = int(payload.get("ownerPid") or 0)
        if not pid_alive(owner):
            return True
        recorded_start = payload.get("ownerStartedAt")
        actual_start = process_started_at(owner)
        if recorded_start and actual_start and abs(float(recorded_start) - actual_start) > 2:
            return True
        return False


def snapshot_from_dict(data: dict[str, Any]) -> Snapshot:
    return Snapshot(
        captured_at=str(data.get("capturedAt") or ""),
        active=dict(data.get("active") or {}),
        services=list(data.get("services") or []),
    )


def cleanup_recorded_children(owner_pid: int) -> None:
    """Stop children recorded in state, with PID-reuse and ownership guards."""
    state = read_json(router_state_file(), {}) or {}
    if int(state.get("controlPid") or 0) != int(owner_pid or 0):
        return
    for name, child in (state.get("children") or {}).items():
        if name == "watchdog":
            continue
        pid = int(child.get("pid") or 0)
        if not pid or pid == os.getpid():
            continue
        recorded = child.get("startTime")
        actual = process_started_at(pid)
        if recorded and actual and abs(float(recorded) - actual) > 2:
            continue
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            continue


def recover_journal(
    journal: RecoveryJournal,
    manager: SystemProxyManager,
    *,
    force: bool = False,
    probe: bool = True,
) -> dict[str, Any]:
    """Restore the journal snapshot if the transaction is stale.

    Returns a result document suitable for logs/UI.  Never overwrites a proxy
    configuration that another program changed while we were active.
    """

    payload = journal.load()
    if not payload:
        return {"recovered": False, "reason": "no_journal"}
    phase = str(payload.get("phase") or "")
    if phase in ("restored", "external_change"):
        return {"recovered": False, "reason": f"phase_{phase}"}
    if not force and not journal.is_stale():
        return {"recovered": False, "reason": "owner_alive"}

    expected_port = int(payload.get("expectedPort") or 0)
    snapshot = snapshot_from_dict(payload.get("snapshot") or {})
    result: dict[str, Any] = {
        "recovered": False,
        "phaseBefore": phase,
        "expectedPort": expected_port,
        "externalChange": False,
        "proxyRestored": False,
        "upstreamReachable": None,
        "internetReachable": None,
    }
    try:
        if phase in ("prepared", "stopping") and not manager.is_ours(expected_port):
            # The crash happened before the proxy write, or a graceful stop
            # already restored it.  There is nothing to roll back.
            journal.update("restored", restoredAt=time.time(), note="nothing_to_restore")
            result.update(recovered=True, proxyRestored=True, reason="nothing_to_restore")
            return result
        if phase != "prepared" and manager.external_change(expected_port):
            journal.update("external_change", detectedAt=time.time())
            result.update(
                recovered=False,
                externalChange=True,
                reason="external_proxy_change_not_overwritten",
            )
            return result
        manager.restore(snapshot, expected_port=expected_port if phase != "prepared" else None)
        verification = {"ok": manager.matches_snapshot(snapshot), "active": manager.active()}
        result["proxyRestored"] = bool(verification.get("ok"))
        journal.update(
            "restored",
            restoredAt=time.time(),
            verification=verification,
        )
        result["recovered"] = True
        result["verification"] = verification
        if not pid_alive(int(payload.get("ownerPid") or 0)):
            cleanup_recorded_children(int(payload.get("ownerPid") or 0))
    except ExternalProxyChange as exc:
        journal.update("external_change", detectedAt=time.time(), error=str(exc))
        result.update(recovered=False, externalChange=True, reason=str(exc))
    except (SystemProxyError, OSError, ValueError) as exc:
        journal.update("failed", error=str(exc), failedAt=time.time())
        result.update(recovered=False, reason=f"restore_failed: {exc}")
        return result

    if probe:
        from router.health import check_network

        health = check_network(
            upstream=str(payload.get("upstream") or ""),
            timeout=4.0,
        )
        result["upstreamReachable"] = health.get("upstream_reachable")
        result["internetReachable"] = health.get("internet_reachable")
        result["health"] = health
    return result


class Watchdog:
    def __init__(
        self,
        journal: RecoveryJournal,
        *,
        owner_pid: int,
        frontend_port: int,
        upstream: str,
        interval: float = 2.0,
        restore_on_upstream_failure: bool = True,
    ):
        self.journal = journal
        self.owner_pid = owner_pid
        self.frontend_port = frontend_port
        self.upstream = upstream
        self.interval = max(0.5, interval)
        self.restore_on_upstream_failure = restore_on_upstream_failure
        self._stop = False

    def stop(self, *_args: Any) -> None:
        self._stop = True

    def _port_open(self, port: int) -> bool:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1.0):
                return True
        except OSError:
            return False

    def run(self) -> int:
        signal.signal(signal.SIGTERM, self.stop)
        signal.signal(signal.SIGINT, self.stop)
        ensure_runtime()
        journal_log = log_path("watchdog.jsonl")
        manager = SystemProxyManager()
        failures = 0
        while not self._stop:
            payload = self.journal.load()
            if not payload:
                return 0
            phase = str(payload.get("phase") or "")
            if phase in ("stopping", "restored", "external_change", "failed"):
                return 0
            owner_alive = pid_alive(self.owner_pid)
            frontend_alive = self._port_open(self.frontend_port)
            upstream_ok = True
            if self.upstream and self.upstream not in ("none", "direct"):
                try:
                    from router.health import tcp_check
                    from urllib.parse import urlsplit

                    parts = urlsplit(self.upstream)
                    upstream_ok = tcp_check(parts.hostname or "", parts.port or 80, 2.0)
                except (ValueError, OSError):
                    upstream_ok = False
            if upstream_ok:
                failures = 0
            else:
                failures += 1
            if phase in ("applied", "active") and manager.external_change(self.frontend_port):
                self.journal.update(
                    "external_change",
                    detectedAt=time.time(),
                    reason="system_proxy_changed_by_other_program",
                )
                self._write(journal_log, "external_change")
                return 0
            if not owner_alive or not frontend_alive or (
                failures >= 3 and self.restore_on_upstream_failure
            ):
                reason = (
                    "owner_exited"
                    if not owner_alive
                    else "frontend_unreachable"
                    if not frontend_alive
                    else "upstream_unreachable"
                )
                self._write(journal_log, reason)
                result = recover_journal(self.journal, manager, force=True)
                self._write(journal_log, "recovered", result)
                self._cleanup_children()
                return 0
            time.sleep(self.interval)
        return 0

    def _cleanup_children(self) -> None:
        cleanup_recorded_children(self.owner_pid)

    def _write(self, path: Path, event: str, **extra: Any) -> None:
        record = {"ts": time.time(), "event": event, **extra}
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as handle:
                handle.write(json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n")
                handle.flush()
        except OSError:
            pass


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Agent Router recovery watchdog")
    parser.add_argument("--owner-pid", type=int, required=True)
    parser.add_argument("--frontend-port", type=int, required=True)
    parser.add_argument("--upstream", default="")
    parser.add_argument("--interval", type=float, default=2.0)
    parser.add_argument("--no-restore-on-upstream-failure", action="store_true")
    parser.add_argument("--journal", default="")
    parser.add_argument("--check-once", action="store_true")
    args = parser.parse_args(argv)
    journal = RecoveryJournal(args.journal or None)
    watchdog = Watchdog(
        journal,
        owner_pid=args.owner_pid,
        frontend_port=args.frontend_port,
        upstream=args.upstream,
        interval=args.interval,
        restore_on_upstream_failure=not args.no_restore_on_upstream_failure,
    )
    if args.check_once:
        return 0 if journal.is_stale() else 1
    return watchdog.run()


if __name__ == "__main__":
    raise SystemExit(main())
