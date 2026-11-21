"""Command-line interface for the macOS LLM Router.

Examples:
  python -m router.cli snapshot
  python -m router.cli takeover --upstream auto
  python -m router.cli status
  python -m router.cli policy set app-xxxx bypass_llm
  python -m router.cli launch --name my-agent -- python3 tests/fixtures/unknown_agent.py
  python -m router.cli launch --agent codex -- --version        # CLI wrapper
  python -m router.cli shim install --agent codex               # dry-run by default
  python -m router.cli sessions / session <id> / stop-session <id>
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
from router.launch import AgentLaunchManager, LaunchError, LaunchPoolExhausted, LaunchRequest
from router.recovery import RecoveryJournal, pid_alive, recover_journal
from router.shim import (
    KNOWN_AGENTS,
    ShimError,
    install_shim,
    render_path_block,
    resolve_real_command,
    shim_status,
    uninstall_shim,
)
from router.system_proxy import SystemProxyManager


def _control_url(port: int) -> str:
    return f"http://127.0.0.1:{port}"


def _http_json(url: str, method: str = "GET", payload: dict[str, Any] | None = None, timeout: float = 5.0) -> tuple[int, Any]:
    data = json.dumps(payload).encode() if payload is not None else None
    # Stage 1: the control API requires the local capability token on every
    # endpoint except /api/health.  The CLI reads it from the 0600 state file
    # written by the daemon; it is never printed or persisted elsewhere.
    headers = {"Content-Type": "application/json"} if data else {}
    try:
        from router.config import control_token_file

        token = control_token_file().read_text(encoding="utf-8").strip()
        if token:
            headers["Authorization"] = f"Bearer {token}"
    except OSError:
        pass
    request = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers=headers,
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


def _launch_unavailable_policy(args: argparse.Namespace, executable: str, exc: Exception) -> int:
    """Explicit failure policy when the router cannot take the launch.

    Default (``fail``): refuse loudly — traffic must never silently leak to
    direct.  ``direct`` (user's explicit choice) execs the real binary with
    a clear stderr warning.
    """

    if getattr(args, "on_unavailable", "fail") == "direct":
        print(
            f"qioqio: router unavailable ({exc}); --on-unavailable direct is set, "
            "starting WITHOUT proxy",
            file=sys.stderr,
        )
        os.execv(executable, [executable, *args.child_args])
    print(
        json.dumps(
            {
                "error": "router_unavailable",
                "detail": str(exc),
                "policy": "fail",
                "hint": "start the daemon (`python -m router.control start`) or pass "
                "--on-unavailable direct to allow unproxied execution explicitly",
            },
            ensure_ascii=False,
        ),
        file=sys.stderr,
    )
    print("qioqio: router unavailable; refusing to run direct (default fail policy)", file=sys.stderr)
    return 2


def _wait_attached(manager: AgentLaunchManager, session_id: str) -> int:
    """Foreground wait for an attach-stdio session; exit with its code.

    The child stays in this process group (start_new_session=False), so the
    terminal delivers Ctrl-C to it directly; the CLI ignores SIGINT and
    forwards SIGTERM/SIGHUP to the child group.
    """

    session = manager.session(session_id) or {}
    pid = int(session.get("rootPid") or 0)

    def _forward(signum: int, _frame: Any) -> None:
        if not pid:
            return
        try:
            os.killpg(os.getpgid(pid), signum)
        except OSError:
            try:
                os.kill(pid, signum)
            except OSError:
                pass

    previous_int = signal.signal(signal.SIGINT, signal.SIG_IGN)
    for sig in (signal.SIGTERM, signal.SIGHUP):
        try:
            signal.signal(sig, _forward)
        except (ValueError, OSError):
            pass
    try:
        while True:
            current = manager.session(session_id) or {}
            status = current.get("status")
            if status != "running":
                code = current.get("exitCode")
                return int(code) if isinstance(code, int) and code >= 0 else 0
            time.sleep(0.2)
    finally:
        signal.signal(signal.SIGINT, previous_int)


def cmd_launch(args: argparse.Namespace) -> int:
    executable = args.executable or ""
    if args.agent and not executable:
        resolved = resolve_real_command(args.agent)
        if not resolved:
            print(
                json.dumps(
                    {
                        "error": "agent_not_found",
                        "detail": f"no real '{args.agent}' found on PATH "
                        "(shim directory excluded)",
                    },
                    ensure_ascii=False,
                )
            )
            return 2
        executable = resolved
    if not executable:
        print(json.dumps({"error": "executable_required"}, ensure_ascii=False))
        return 2
    environment: dict[str, str] = {}
    for item in args.env or []:
        key, sep, value = item.partition("=")
        if sep and key:
            environment[key] = value
    source = "cli_wrapper" if (args.agent or args.from_shim) else "console_launch"
    if args.attach_stdio:
        # Interactive wrapper: the child owns the terminal, so the launch
        # must happen in this process (a daemon-side launch would detach it
        # from the TTY).
        try:
            manager = AgentLaunchManager()
            session = manager.launch(
                LaunchRequest(
                    executable=executable,
                    args=list(args.child_args),
                    cwd=args.cwd or None,
                    name=args.name,
                    environment=environment or None,
                    source=source,
                    attach_stdio=True,
                )
            )
        except (LaunchError, FileNotFoundError) as exc:
            return _launch_unavailable_policy(args, executable, exc)
        print(
            f"qioqio: session {session['launchSessionId']} "
            f"(dedicated proxy 127.0.0.1:{session['proxyPort']})",
            file=sys.stderr,
        )
        return _wait_attached(manager, str(session["launchSessionId"]))
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    payload = {
        "executable": executable,
        "args": args.child_args,
        "cwd": args.cwd,
        "name": args.name,
        "environment": environment,
        "source": source,
    }
    status, body = _http_json(_control_url(control_port) + "/api/launch", method="POST", payload=payload, timeout=15.0)
    if status == 0:
        try:
            manager = AgentLaunchManager()
            body = manager.launch(
                LaunchRequest(
                    executable=executable,
                    args=list(args.child_args),
                    cwd=args.cwd or None,
                    name=args.name,
                    environment=environment or None,
                    source=source,
                )
            )
            status = 201
        except LaunchError as exc:
            return _launch_unavailable_policy(args, executable, exc)
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status in (200, 201) else 1


def _cmd_session_detail(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(_control_url(control_port) + f"/api/launch/{args.session_id}")
    if status == 0:
        body = AgentLaunchManager().session(args.session_id)
        status = 200 if body else 404
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status == 200 else 1


def _cmd_session_events(args: argparse.Namespace) -> int:
    state = _read_state()
    control_port = int(state.get("controlPort") or args.control_port)
    status, body = _http_json(
        _control_url(control_port) + f"/api/launch/{args.session_id}/events"
    )
    if status == 0:
        manager = AgentLaunchManager()
        if manager.session(args.session_id) is None:
            print(json.dumps({"error": "not_found"}, ensure_ascii=False))
            return 1
        body = {"events": manager.recent_events(args.session_id, limit=args.limit)}
        status = 200
    print(json.dumps(body, ensure_ascii=False, indent=2))
    return 0 if status == 200 else 1


def cmd_shim(args: argparse.Namespace) -> int:
    agents = list(getattr(args, "agent", None) or KNOWN_AGENTS)
    target_dir = getattr(args, "target_dir", "") or None
    if args.shim_command == "status":
        rows = shim_status(target_dir or None)
        print(json.dumps({"shims": rows}, ensure_ascii=False, indent=2))
        return 0
    if args.shim_command == "install":
        plans = []
        failed = False
        for name in agents:
            try:
                plan = install_shim(
                    name,
                    target_dir=target_dir or None,
                    dry_run=not args.yes,
                    force=args.force,
                )
                plans.append(plan)
            except ShimError as exc:
                plans.append({"agent": name, "error": str(exc)})
                failed = True
        print(
            json.dumps(
                {
                    "dryRun": not args.yes,
                    "note": "this command never edits shell config files; add the "
                    "PATH block below manually to activate",
                    "plans": plans,
                    "pathBlock": render_path_block(target_dir or None),
                },
                ensure_ascii=False,
                indent=2,
            )
        )
        return 1 if failed else 0
    if args.shim_command == "uninstall":
        plans = []
        failed = False
        for name in agents:
            try:
                plan = uninstall_shim(name, target_dir=target_dir or None, dry_run=not args.yes)
                plans.append(plan)
            except ShimError as exc:
                plans.append({"agent": name, "error": str(exc)})
                failed = True
        print(json.dumps({"dryRun": not args.yes, "plans": plans}, ensure_ascii=False, indent=2))
        return 1 if failed else 0
    return 2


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
    p.add_argument(
        "--agent",
        default="",
        help="agent command name (e.g. codex); resolves the real binary on PATH, "
        "excluding the QioQio shim directory; marks the session cli_wrapper",
    )
    p.add_argument(
        "--attach-stdio",
        action="store_true",
        help="interactive mode: child keeps stdin/stdout/stderr/TTY and the CLI "
        "exits with the child's exit code",
    )
    p.add_argument(
        "--from-shim",
        action="store_true",
        help="internal: set by PATH shims; marks the session cli_wrapper",
    )
    p.add_argument(
        "--on-unavailable",
        choices=("fail", "direct"),
        default="fail",
        help="policy when the router cannot take the launch: fail loudly (default, "
        "never leaks traffic direct) or run direct with a warning (explicit user choice)",
    )
    p.add_argument("executable", nargs="?", default="", help="executable path (or use --agent)")
    p.add_argument("child_args", nargs=argparse.REMAINDER)
    p.set_defaults(func=cmd_launch)

    p = sub.add_parser("sessions", help="list launch sessions")
    p.set_defaults(func=cmd_sessions)

    p = sub.add_parser("session", help="show one launch session's detail")
    p.add_argument("session_id")
    p.set_defaults(func=_cmd_session_detail)

    p = sub.add_parser("session-events", help="show a launch session's lifecycle events")
    p.add_argument("session_id")
    p.add_argument("--limit", type=int, default=200)
    p.set_defaults(func=_cmd_session_events)

    p = sub.add_parser("stop-session", help="stop a launch session")
    p.add_argument("session_id")
    p.set_defaults(func=cmd_stop_session)

    p = sub.add_parser("shim", help="optional PATH shim management (dry-run by default)")
    shim_sub = p.add_subparsers(dest="shim_command", required=True)
    shim_install = shim_sub.add_parser("install")
    shim_install.add_argument("--agent", action="append", default=[], help="command name (repeatable; default codex+claude)")
    shim_install.add_argument("--yes", action="store_true", help="actually write shim scripts (default: dry-run plan only)")
    shim_install.add_argument("--force", action="store_true", help="allow replacing an existing QioQio shim file")
    shim_install.add_argument("--target-dir", default="", help="override shim directory (tests/isolation)")
    shim_install.set_defaults(func=cmd_shim)
    shim_uninstall = shim_sub.add_parser("uninstall")
    shim_uninstall.add_argument("--agent", action="append", default=[])
    shim_uninstall.add_argument("--yes", action="store_true")
    shim_uninstall.add_argument("--target-dir", default="")
    shim_uninstall.set_defaults(func=cmd_shim)
    shim_status_cmd = shim_sub.add_parser("status")
    shim_status_cmd.add_argument("--target-dir", default="")
    shim_status_cmd.set_defaults(func=cmd_shim)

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
