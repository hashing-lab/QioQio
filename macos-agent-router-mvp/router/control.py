"""Loopback control API and long-lived supervisor entrypoint.

Endpoints:
  GET  /api/health
  GET  /api/status
  GET  /api/discovery
  PATCH /api/applications/<applicationId>   {"policy": "inherit|bypass_llm|bypass_all"}
  GET  /api/endpoints
  PUT  /api/endpoints                       {"endpoints": [...]}
  GET  /api/launch
  POST /api/launch                          {"executable": "...", "args": [...], ...}
  POST /api/launch/<sessionId>/stop
  POST /api/shutdown

No authentication is used because the listener is loopback-only and the MVP
has no remote control plane.  The API never returns prompts or credentials.
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import unquote, urlsplit

from router.discovery import DiscoveryStore
from router.endpoints import EndpointRegistry
from router.launch import AgentLaunchManager, LaunchRequest
from router.model_selection import ModelSelectionStrategy
from router.orchestrator import RouterOptions, RouterSupervisor
from router.policy import BypassPolicy


class ApiState:
    def __init__(self, supervisor: RouterSupervisor):
        self.supervisor = supervisor
        self.discovery = supervisor.discovery
        self.registry = supervisor.registry
        self.policy = supervisor.policy
        self.models = ModelSelectionStrategy()
        self.launcher = AgentLaunchManager()
        self.shutdown_requested = threading.Event()


class ControlHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "AgentRouterControl/0.2"
    state: ApiState

    def log_message(self, fmt: str, *args: Any) -> None:
        return

    def _json(self, status: int, payload: Any) -> None:
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, OSError):
            pass

    def _body(self) -> dict[str, Any]:
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length < 0 or length > 1024 * 1024:
            raise ValueError("invalid body size")
        raw = self.rfile.read(length) if length else b""
        if not raw:
            return {}
        data = json.loads(raw.decode("utf-8"))
        if not isinstance(data, dict):
            raise ValueError("expected a JSON object")
        return data

    def do_GET(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path.rstrip("/") or "/"
        try:
            if path in ("/api/health", "/health"):
                status = self.state.supervisor.status()
                self._json(
                    200,
                    {
                        "status": "ok" if status.get("health", {}).get("frontend") else "degraded",
                        "service": "agent-router-control",
                        "pid": os.getpid(),
                        "checked_at": time.time(),
                        "summary": status,
                    },
                )
                return
            if path == "/api/status":
                self._json(200, self.state.supervisor.status())
                return
            if path == "/api/discovery":
                self._json(
                    200,
                    {"applications": self.state.discovery.list(self.state.policy)},
                )
                return
            if path == "/api/endpoints":
                self._json(200, self.state.registry.snapshot())
                return
            if path == "/api/models":
                self._json(200, self.state.models.snapshot())
                return
            if path == "/api/launch":
                self._json(200, {"sessions": self.state.launcher.sessions()})
                return
            if path.startswith("/api/launch/"):
                session_id = unquote(path.split("/")[-1])
                session = self.state.launcher.session(session_id)
                if session is None:
                    self._json(404, {"error": "not_found"})
                else:
                    self._json(200, session)
                return
            self._json(404, {"error": "not_found"})
        except ValueError as exc:
            self._json(400, {"error": str(exc)})
        except Exception as exc:  # noqa: BLE001
            self._json(500, {"error": str(exc)[:300]})

    def do_PATCH(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if not path.startswith("/api/applications/"):
            self._json(404, {"error": "not_found"})
            return
        app_id = unquote(path.split("/")[-1])
        try:
            body = self._body()
            policy_name = str(body.get("policy") or "")
            record = self.state.discovery.get(app_id, self.state.policy)
            if record is None:
                self._json(404, {"error": "application_not_found"})
                return
            stable_key = str(record.get("stableKey") or "")
            if not stable_key:
                self._json(400, {"error": "application_has_no_stable_identity"})
                return
            self.state.policy.set_application_policy(stable_key, policy_name)
            updated = self.state.discovery.get(app_id, self.state.policy)
            self._json(200, {"application": updated})
        except ValueError as exc:
            self._json(400, {"error": str(exc)})
        except Exception as exc:  # noqa: BLE001
            self._json(500, {"error": str(exc)[:300]})

    def do_PUT(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path == "/api/endpoints":
            try:
                body = self._body()
                self.state.registry.write(body)
                self._json(200, self.state.registry.snapshot())
            except ValueError as exc:
                self._json(400, {"error": str(exc)})
            except Exception as exc:  # noqa: BLE001
                self._json(500, {"error": str(exc)[:300]})
            return
        if path == "/api/models":
            try:
                body = self._body()
                self.state.models.write(body)
                self._json(200, self.state.models.snapshot())
            except ValueError as exc:
                self._json(400, {"error": str(exc)})
            except Exception as exc:  # noqa: BLE001
                self._json(500, {"error": str(exc)[:300]})
            return
        self._json(404, {"error": "not_found"})

    def do_POST(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path.rstrip("/") or "/"
        try:
            if path == "/api/launch":
                body = self._body()
                request = LaunchRequest(
                    executable=str(body.get("executable") or ""),
                    args=[str(item) for item in body.get("args") or []],
                    cwd=str(body["cwd"]) if body.get("cwd") else None,
                    environment={
                        str(k): str(v)
                        for k, v in (body.get("environment") or {}).items()
                    }
                    if isinstance(body.get("environment"), dict)
                    else None,
                    name=str(body.get("name") or ""),
                )
                if not request.executable:
                    self._json(400, {"error": "executable_required"})
                    return
                session = self.state.launcher.launch(request)
                self._json(201, session)
                return
            if path.startswith("/api/launch/") and path.endswith("/stop"):
                session_id = unquote(path.split("/")[-2])
                session = self.state.launcher.stop(session_id)
                if session is None:
                    self._json(404, {"error": "not_found"})
                else:
                    self._json(200, session)
                return
            if path == "/api/shutdown":
                self.state.shutdown_requested.set()
                self._json(202, {"status": "shutting_down"})
                threading.Thread(target=self.server.shutdown, daemon=True).start()
                return
            self._json(404, {"error": "not_found"})
        except ValueError as exc:
            self._json(400, {"error": str(exc)})
        except Exception as exc:  # noqa: BLE001
            self._json(500, {"error": str(exc)[:300]})


def make_handler(state: ApiState) -> type[ControlHandler]:
    return type("BoundControlHandler", (ControlHandler,), {"state": state})


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Agent Router control/supervisor")
    parser.add_argument("--listen-host", default="127.0.0.1")
    parser.add_argument("--control-port", type=int, default=18082)
    parser.add_argument("--proxy-port", type=int, default=18080)
    parser.add_argument("--mitm-port", type=int, default=18081)
    parser.add_argument("--gateway-port", type=int, default=8787)
    parser.add_argument("--upstream", default="auto")
    parser.add_argument("--service-mode", choices=("active", "all"), default="active")
    parser.add_argument("--tool-mode", choices=("off", "auto", "force"), default="off")
    parser.add_argument("--delay", type=float, default=0.02)
    parser.add_argument("--no-takeover", action="store_true")
    parser.add_argument("--no-startup-probe", action="store_true")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    options = RouterOptions(
        listen_host=args.listen_host,
        listen_port=args.proxy_port,
        mitm_port=args.mitm_port,
        gateway_port=args.gateway_port,
        control_port=args.control_port,
        upstream=args.upstream,
        service_mode=args.service_mode,
        tool_mode=args.tool_mode,
        delay=args.delay,
        takeover=not args.no_takeover,
        startup_probe=not args.no_startup_probe,
    )
    supervisor = RouterSupervisor(options)
    state = ApiState(supervisor)
    server = ThreadingHTTPServer(
        (args.listen_host, args.control_port), make_handler(state)
    )
    server.daemon_threads = True
    if args.listen_host not in ("127.0.0.1", "localhost"):
        print("refusing to bind control API outside loopback", file=sys.stderr)
        return 2

    try:
        supervisor.start()
    except Exception as exc:  # noqa: BLE001
        server.server_close()
        print(json.dumps({"event": "start_failed", "error": str(exc)}), flush=True)
        return 1

    def shutdown(_signum: int, _frame: Any) -> None:
        state.shutdown_requested.set()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    print(
        json.dumps(
            {
                "event": "ready",
                "control": f"http://{args.listen_host}:{args.control_port}",
                "proxy": f"http://{options.listen_host}:{options.listen_port}",
                "mitm": options.mitm_port,
                "gateway": options.gateway_port,
                "upstream": supervisor.upstream,
                "takeover": options.takeover,
            }
        ),
        flush=True,
    )
    try:
        server.serve_forever(poll_interval=0.2)
    finally:
        server.server_close()
        state.launcher.shutdown_all()
        result = supervisor.stop(restore=True)
        print(json.dumps({"event": "stopped", **result}), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
