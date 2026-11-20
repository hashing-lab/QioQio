"""Command-line interface for the macOS LLM Router.

Examples:
  python -m router.cli snapshot
  python -m router.cli takeover --upstream auto
  python -m router.cli status
  python -m router.cli policy set app-xxxx bypass_llm
  python -m router.cli launch --name my-agent -- python3 tests/fixtures/unknown_agent.py
  python -m router.cli restore
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

from router.config import ROOT, ensure_runtime, log_path, recovery_journal_file, router_state_file, read_json, runtime_dir
from router.discovery import DiscoveryStore
from router.launch import AgentLaunchManager, LaunchRequest
from router.recovery import RecoveryJournal, pid_alive, recover_journal
from router.system_proxy import SystemProxyManager


def _control_url(port: int) -> str:
    return f"http://127.0.0.1:{port}"


def _http_json(url: str, method: str = "GET", payload: dict[str, Any] | None = None, timeout: float = 5.0) -> tuple[int, Any]:
    data = json.dumps(payload).encode() if payload is not None else None
    request = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"} if data else {},
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            body = response.read()
            return response.status, json.loads(body) if body else {}
    except urllib.error.HTTPError as exc:
        body = exc.read()
        try:
            return exc.code, json.loads(body) if body else {}
        except json.JSONDecodeError:
            return exc.code, {"error": body.decode("utf-8", "replace")[:300]}
    except (urllib.error.URLError, OSError, json.JSONDecodeError) as exc:
        return 0, {"error": str(exc)}


def _wait_control(port: int, process: subprocess.Popen | None = None, timeout: float = 30.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if process is not None and process.poll() is not None:
            return False
        status, _ = _http_json(_control_url(port) + "/api/health", timeout=1.0)
        if status == 200:
            return True
        time.sleep(0.25)
    return False


def _read_state() -> dict[str, Any]:
    return read_json(router_state_file(), {}) or {}


def cmd_snapshot(args: argparse.Namespace) -> int:
    manager = SystemProxyManager()
    snapshot = manager.snapshot()
    payload = snapshot.to_dict()
    payload["active"] = snapshot.active
    print(json.dumps(payload, ensure_ascii=False, indent=2))
    return 0


def cmd_takeover(args: argparse.Namespace) -> int:
    ensure_runtime()
    state = _read_state()
    if state.get("controlPid") and pid_alive(int(state["controlPid"])):
        status, body = _http_json(_control_url(int(state.get("controlPort", 18082))) + "/api/status")
        if status == 200:
            print(json.dumps({"event": "already_running", "status": body}, ensure_ascii=False, indent=2))
            return 0
    argv = [
        sys.executable,
        "-m",
        "router.control",
        "--control-port",
        str(args.control_port),
        "--proxy-port",
        str(args.proxy_port),
        "--mitm-port",
        str(args.mitm_port),
        "--gateway-port",
        str(args.gateway_port),
        "--upstream",
        args.upstream,
        "--service-mode",
        args.service_mode,
        "--tool-mode",
        args.tool_mode,
        "--delay",
        str(args.delay),
    ]
    if args.no_takeover:
        argv.append("--no-takeover")
    if args.no_startup_probe:
        argv.append("--no-startup-probe")
    log = log_path("control.log")
    log.parent.mkdir(parents=True, exist_ok=True)
    handle = log.open("a", encoding="utf-8")
    process = subprocess.Popen(
        argv,
        cwd=str(ROOT),
        stdout=handle,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    if not _wait_control(args.control_port, process, timeout=args.timeout):
        handle.close()
        tail = log.read_text(encoding="utf-8", errors="replace")[-2000:] if log.exists() else ""
        print(json.dumps({"event": "takeover_failed", "tail": tail}, ensure_ascii=False, indent=2))
        return 1
    status, body = _http_json(_control_url(args.control_port) + "/api/status")
    print(json.dumps({"event": "takeover_ready", "controlPid": process.pid, "status": body}, ensure_ascii=False, indent=2))
    return 0 if status == 200 else 1


def cmd_restore(args: argparse.Namespace) -> int:
    state = _read_state()
    control_pid = int(state.get("controlPid") or 0)
    control_port = int(state.get("controlPort") or 18082)
    if control_pid and pid_alive(control_pid):
        status, _ = _http_json(_control_url(control_port) + "/api/shutdown", method="POST", payload={})
        deadline = time.time() + 20
        while time.time() < deadline and pid_alive(control_pid):
            time.sleep(0.2)
        if pid_alive(control_pid):
            try:
                os.killpg(os.getpgid(control_pid), signal.SIGTERM)
            except OSError:
                os.kill(control_pid, signal.SIGTERM)
    manager = SystemProxyManager()
    journal = RecoveryJournal()
    payload = journal.load()
    if payload and payload.get("phase") not in ("restored", "external_change"):
        result = recover_journal(journal, manager, force=True)
    else:
        result = {"recovered": False, "reason": "no_active_journal", "phase": (payload or {}).get("phase")}
    print(json.dumps({"event": "restore", **result}, ensure_ascii=False, indent=2))
    return 0 if result.get("recovered") or result.get("reason") == "no_active_journal" else 1


def cmd_status(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(_control_url(control_port) + "/api/status", timeout=3.0)
    if status == 200:
        print(json.dumps(body, ensure_ascii=False, indent=2))
        return 0
    manager = SystemProxyManager()
    journal = RecoveryJournal()
    try:
        active = manager.active()
    except Exception as exc:  # noqa: BLE001
        active = {"error": str(exc)}
    print(
        json.dumps(
            {
                "running": False,
                "state": state,
                "activeProxy": active,
                "journal": journal.load(),
                "controlError": body.get("error") if isinstance(body, dict) else body,
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 1


def cmd_recover(args: argparse.Namespace) -> int:
    manager = SystemProxyManager()
    journal = RecoveryJournal()
    result = recover_journal(journal, manager, force=args.force)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result.get("recovered") or result.get("reason") in ("no_journal", "phase_restored") else 1


def cmd_discovery(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(_control_url(control_port) + "/api/discovery")
    if status != 200:
        from router.policy import BypassPolicy

        body = {"applications": DiscoveryStore().list(BypassPolicy())}
        status = 0
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status in (0, 200) else 1


def cmd_policy(args: argparse.Namespace) -> int:
    if args.policy_command == "show":
        from router.policy import BypassPolicy

        print(json.dumps(BypassPolicy().snapshot(), ensure_ascii=False, indent=2))
        return 0
    if args.policy_command == "set":
        state = _read_state()
        control_port = int(state.get("controlPort") or args.control_port)
        status, body = _http_json(
            _control_url(control_port) + "/api/applications/" + args.application_id,
            method="PATCH",
            payload={"policy": args.value},
        )
        if status == 0:
            from router.policy import BypassPolicy

            policy = BypassPolicy()
            record = DiscoveryStore().get(args.application_id, policy)
            if record is None:
                print(json.dumps({"error": "application_not_found"}))
                return 1
            policy.set_application_policy(record["stableKey"], args.value)
            body = {"application": DiscoveryStore().get(args.application_id, policy)}
            status = 200
        print(json.dumps(body, ensure_ascii=False, indent=2))
        return 0 if status == 200 else 1
    return 2


def cmd_endpoints(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(_control_url(control_port) + "/api/endpoints")
    if status != 200:
        from router.endpoints import EndpointRegistry

        body = EndpointRegistry().snapshot()
        status = 0
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status in (0, 200) else 1


def cmd_models(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    if args.models_command == "show":
        status, body = _http_json(_control_url(control_port) + "/api/models")
        if status != 200:
            from router.model_selection import ModelSelectionStrategy

            body = ModelSelectionStrategy().snapshot()
            status = 0
        print(json.dumps(body, ensure_ascii=False, indent=2))
        return 0 if status in (0, 200) else 1
    if args.models_command == "set":
        from pathlib import Path as _Path

        data = json.loads(_Path(args.file).read_text(encoding="utf-8"))
        status, body = _http_json(
            _control_url(control_port) + "/api/models", method="PUT", payload=data
        )
        print(json.dumps(body, ensure_ascii=False, indent=2))
        return 0 if status == 200 else 1
    return 2


def cmd_launch(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    environment: dict[str, str] = {}
    for item in args.env or []:
        key, sep, value = item.partition("=")
        if sep and key:
            environment[key] = value
    payload = {
        "executable": args.executable,
        "args": args.child_args,
        "cwd": args.cwd,
        "name": args.name,
        "environment": environment,
    }
    status, body = _http_json(_control_url(control_port) + "/api/launch", method="POST", payload=payload, timeout=15.0)
    if status == 0:
        manager = AgentLaunchManager()
        body = manager.launch(
            LaunchRequest(
                executable=args.executable,
                args=args.child_args,
                cwd=args.cwd,
                name=args.name,
                environment=environment,
            )
        )
        status = 201
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status in (200, 201) else 1


def cmd_sessions(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(_control_url(control_port) + "/api/launch")
    if status != 200:
        body = {"sessions": AgentLaunchManager().sessions()}
        status = 0
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status in (0, 200) else 1


def cmd_stop_session(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(
        _control_url(control_port) + f"/api/launch/{args.session_id}/stop",
        method="POST",
        payload={},
    )
    if status == 0:
        body = AgentLaunchManager().stop(args.session_id)
        status = 200 if body else 404
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status == 200 else 1


def cmd_doctor(args: argparse.Namespace) -> int:
    from router.health import check_network, gateway_health

    state = _read_state()
    manager = SystemProxyManager()
    try:
        active = manager.active()
    except Exception as exc:  # noqa: BLE001
        active = {"error": str(exc)}
    control_port = int(state.get("controlPort") or 18082)
    control_status, control_body = _http_json(_control_url(control_port) + "/api/health", timeout=2.0)
    proxy_port = int(state.get("listenPort") or 18080)
    from router.health import tcp_check

    result = {
        "control": {"reachable": control_status == 200, "body": control_body},
        "frontend": tcp_check("127.0.0.1", proxy_port, 1.0),
        "gateway": gateway_health(f"http://127.0.0.1:{int(state.get('gatewayPort') or 8787)}"),
        "systemProxy": {
            "http": [active.get("HTTPProxy"), active.get("HTTPPort"), active.get("HTTPEnable")],
            "https": [active.get("HTTPSProxy"), active.get("HTTPSPort"), active.get("HTTPSEnable")],
            "pac": active.get("ProxyAutoConfigEnable"),
        },
        "network": check_network(upstream=str(state.get("upstream") or ""), timeout=4.0),
    }
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result["control"]["reachable"] and result["frontend"] else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="macOS LLM Router control CLI")
    parser.add_argument("--control-port", type=int, default=18082)
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("snapshot", help="print the complete SystemConfiguration snapshot")
    p.set_defaults(func=cmd_snapshot)

    p = sub.add_parser("takeover", help="start the system-proxy router and take over")
    p.add_argument("--control-port", type=int, default=18082)
    p.add_argument("--proxy-port", type=int, default=18080)
    p.add_argument("--mitm-port", type=int, default=18081)
    p.add_argument("--gateway-port", type=int, default=8787)
    p.add_argument("--upstream", default="auto")
    p.add_argument("--service-mode", choices=("active", "all"), default="active")
    p.add_argument("--tool-mode", choices=("off", "auto", "force"), default="off")
    p.add_argument("--delay", type=float, default=0.02)
    p.add_argument("--timeout", type=float, default=40.0)
    p.add_argument("--no-takeover", action="store_true")
    p.add_argument("--no-startup-probe", action="store_true")
    p.set_defaults(func=cmd_takeover)

    p = sub.add_parser("restore", help="restore the original proxy configuration")
    p.set_defaults(func=cmd_restore)

    p = sub.add_parser("status", help="show router and system proxy status")
    p.set_defaults(func=cmd_status)

    p = sub.add_parser("recover", help="restore a stale takeover journal")
    p.add_argument("--force", action="store_true")
    p.set_defaults(func=cmd_recover)

    p = sub.add_parser("discovery", help="list discovered applications")
    p.set_defaults(func=cmd_discovery)

    p = sub.add_parser("policy", help="show or change application policy")
    policy_sub = p.add_subparsers(dest="policy_command", required=True)
    policy_show = policy_sub.add_parser("show")
    policy_show.set_defaults(func=cmd_policy, policy_command="show")
    policy_set = policy_sub.add_parser("set")
    policy_set.add_argument("application_id")
    policy_set.add_argument("value", choices=("inherit", "bypass_llm", "bypass_all"))
    policy_set.set_defaults(func=cmd_policy, policy_command="set")

    p = sub.add_parser("endpoints", help="show the endpoint registry")
    p.set_defaults(func=cmd_endpoints)

    p = sub.add_parser("models", help="show or replace model-selection config")
    models_sub = p.add_subparsers(dest="models_command", required=True)
    models_show = models_sub.add_parser("show")
    models_show.set_defaults(func=cmd_models, models_command="show")
    models_set = models_sub.add_parser("set")
    models_set.add_argument("file")
    models_set.set_defaults(func=cmd_models, models_command="set")

    p = sub.add_parser("launch", help="launch an agent with a dedicated proxy session")
    p.add_argument("--name", default="")
    p.add_argument("--cwd", default="")
    p.add_argument("--env", action="append", default=[], help="KEY=VALUE (repeatable)")
    p.add_argument("executable")
    p.add_argument("child_args", nargs=argparse.REMAINDER)
    p.set_defaults(func=cmd_launch)

    p = sub.add_parser("sessions", help="list launch sessions")
    p.set_defaults(func=cmd_sessions)

    p = sub.add_parser("stop-session", help="stop a launch session")
    p.add_argument("session_id")
    p.set_defaults(func=cmd_stop_session)

    p = sub.add_parser("doctor", help="check control/frontend/gateway/network")
    p.set_defaults(func=cmd_doctor)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    # Strip a leading "--" from REMAINDER for launch.
    if getattr(args, "child_args", None):
        args.child_args = [item for item in args.child_args if item != "--"]
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main())
