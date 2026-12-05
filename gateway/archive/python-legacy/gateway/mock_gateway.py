#!/usr/bin/env python3
"""Minimal local LLM gateway used to prove response substitution.

Run:
    python3 -m gateway.mock_gateway --port 8787

The gateway accepts Anthropic Messages, OpenAI Chat Completions and OpenAI
Responses requests, records only non-secret metadata, routes to mock-fast or
mock-strong, and returns a protocol-compatible JSON or SSE response.
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from capture.llm import (
    ANTHROPIC_MESSAGES,
    OPENAI_CHAT,
    OPENAI_RESPONSES,
    PROTOCOLS,
    detect_protocol,
    extract_request_metadata,
)
from gateway.protocols import (
    build_non_stream_response,
    build_sse_events,
    estimate_tokens,
    make_tool_call,
    response_headers,
)
from gateway.routing import RouteDecision, decide
from gateway.store import JsonlLog, Stats
from gateway.websocket import WebSocketConnection, accept_key, is_websocket_upgrade
from gateway.ws_responses import ResponsesWebSocketSession

DEFAULT_LOG = Path(__file__).resolve().parents[1] / ".runtime" / "gateway.jsonl"


class GatewayState:
    def __init__(
        self,
        log: JsonlLog,
        stats: Stats,
        delay: float,
        tool_mode: str,
        max_body: int,
        ws_upstream_url: str = "",
        route_heuristic: bool = False,
    ):
        self.log = log
        self.stats = stats
        self.delay = delay
        self.tool_mode = tool_mode
        self.max_body = max_body
        self.ws_upstream_url = ws_upstream_url
        # ARCH §10: content-based difficulty routing is NOT part of the MVP.
        # The heuristic decide() stays available only as an explicitly opted-in
        # test mode (--route-heuristic); a direct call without routing headers
        # observes (keeps the original model) like the canonical keep strategy.
        self.route_heuristic = route_heuristic


def _clean_path(path: str) -> str:
    value = path
    if "://" in value:
        value = urlsplit(value).path or "/"
    return value.split("?", 1)[0].rstrip("/") or "/"


def _infer_protocol(path: str) -> str | None:
    clean = _clean_path(path)
    if clean == "/v1/messages":
        return ANTHROPIC_MESSAGES
    if clean == "/v1/chat/completions":
        return OPENAI_CHAT
    if clean in ("/v1/responses", "/backend-api/codex/responses"):
        return OPENAI_RESPONSES
    return None


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "AgentRouterMock/0.1"
    state: GatewayState  # set by make_handler

    def log_message(self, fmt: str, *args: Any) -> None:  # noqa: A003
        # BaseHTTPRequestHandler would write request lines (including paths) to
        # stderr.  We keep stdout/stderr for lifecycle messages only.
        return

    def _send_json(self, status: int, payload: dict[str, Any], extra_headers: dict[str, str] | None = None) -> None:
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self.close_connection = True
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        for key, value in (extra_headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        try:
            self.wfile.write(body)
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self) -> None:  # noqa: N802
        path = _clean_path(self.path)
        if is_websocket_upgrade(self.headers):
            self._handle_websocket(path)
            return
        if path == "/health":
            self._send_json(200, {
                "status": "ok",
                "service": "agent-router-mock-gateway",
                "version": "0.1",
                "pid": os.getpid(),
                "tool_mode": self.state.tool_mode,
            })
            return
        if path == "/stats":
            self._send_json(200, self.state.stats.snapshot())
            return
        self._send_json(404, {"error": "not_found"})

    def _handle_websocket(self, path: str) -> None:
        protocol = self.headers.get("X-Mock-Protocol", "") or _infer_protocol(self.path)
        if protocol != OPENAI_RESPONSES:
            self.send_error(404, "unsupported WebSocket endpoint")
            return
        version = str(self.headers.get("Sec-WebSocket-Version", "") or "")
        key = str(self.headers.get("Sec-WebSocket-Key", "") or "")
        if version != "13" or not key:
            self.send_error(400, "invalid WebSocket handshake")
            return
        if self.state.ws_upstream_url:
            upstream = self.state.ws_upstream_url
            if not (upstream.startswith("http://127.0.0.1") or upstream.startswith("http://localhost")):
                self.send_error(400, "ws_upstream_url must be loopback http://")
                return

        self.close_connection = True
        self.send_response_only(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept_key(key))
        offered = str(self.headers.get("Sec-WebSocket-Protocol", "") or "")
        if offered:
            # The gateway speaks JSON text frames; selecting the first offered
            # subprotocol is the least surprising behaviour for local tests.
            self.send_header("Sec-WebSocket-Protocol", offered.split(",", 1)[0].strip())
        # Deliberately no Sec-WebSocket-Extensions: permessage-deflate is
        # declined, so both peers use plain RFC 6455 frames.
        self.end_headers()
        try:
            self.wfile.flush()
        except OSError:
            return

        connection = WebSocketConnection(
            self.rfile,
            self.wfile,
            self.connection,
            max_message=self.state.max_body,
        )
        session = ResponsesWebSocketSession(
            connection,
            self.state,
            original_host=self.headers.get("X-Mock-Original-Host", "")
            or self.headers.get("Host", ""),
            path=self.path,
            pid=self.headers.get("X-Mock-Pid", ""),
            process=self.headers.get("X-Mock-Process", ""),
            capture_mode=self.headers.get("X-Mock-Capture-Mode", "direct"),
            gateway=f"http://127.0.0.1:{self.server.server_address[1]}",
            application=self.headers.get("X-Mock-App", ""),
            application_source=self.headers.get("X-Mock-App-Source", ""),
            application_confidence=self.headers.get("X-Mock-App-Confidence", ""),
            launch_session_id=self.headers.get("X-Mock-Launch-Session", ""),
            endpoint_id=self.headers.get("X-Mock-Endpoint-Id", ""),
            decision=self.headers.get("X-Mock-Decision", ""),
            requested_model=self.headers.get("X-Mock-Requested-Model", ""),
            route_mode=self.headers.get("X-Mock-Route-Mode", ""),
        )
        try:
            session.run()
        except OSError:
            pass

    def do_POST(self) -> None:  # noqa: N802
        request_id = uuid.uuid4().hex[:16]
        started = time.time()
        path = _clean_path(self.path)
        original_host = self.headers.get("X-Mock-Original-Host", "")
        protocol_header = self.headers.get("X-Mock-Protocol", "")
        protocol = protocol_header if protocol_header in PROTOCOLS else _infer_protocol(self.path)
        if protocol is None:
            self._send_json(404, {"error": "unsupported_endpoint"})
            return

        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length < 0 or length > self.state.max_body:
            self._send_json(413, {"error": "request_too_large"})
            return

        raw = self.rfile.read(length) if length else b""
        try:
            payload = json.loads(raw.decode("utf-8")) if raw else {}
        except (UnicodeDecodeError, json.JSONDecodeError):
            self._send_json(400, {"error": "invalid_json"})
            return
        if not isinstance(payload, dict):
            self._send_json(400, {"error": "expected_json_object"})
            return

        meta = extract_request_metadata(protocol, payload)
        requested_model = str(self.headers.get("X-Mock-Requested-Model", "") or "").strip()
        route_mode = str(self.headers.get("X-Mock-Route-Mode", "") or "").strip().lower()
        # The route_mode recorded on the log line: the explicit header wins,
        # otherwise what the decision branch actually did (rule/keep/heuristic).
        effective_mode = route_mode or ("rule" if requested_model else "")
        if route_mode == "keep":
            # Canonical `keep` strategy: parse and record the request but
            # answer with the ORIGINAL model — never rewrite (ARCH §5).
            decision = RouteDecision(
                model=meta.model or "original-model-unknown",
                score=0.0,
                reason="keep_original",
            )
        elif requested_model:
            decision = RouteDecision(
                model=requested_model,
                score=0.0,
                reason="rule_model_selection",
            )
        elif getattr(self.state, "route_heuristic", False):
            # Explicit opt-in test mode (--route-heuristic); never on the
            # product path (ARCH §10: automatic difficulty routing is out of
            # scope for the MVP).
            decision = decide(meta)
            effective_mode = "heuristic"
        else:
            # A direct gateway call without routing headers (e.g. the
            # onboarding probe) must observe, not auto-route: keep the
            # original model exactly like the canonical keep strategy.
            decision = RouteDecision(
                model=meta.model or "original-model-unknown",
                score=0.0,
                reason="no_route_headers_keep_original",
            )
            effective_mode = "keep"
        tool_call = make_tool_call(meta, payload, self.state.tool_mode)
        stream = bool(payload.get("stream")) or self.headers.get("X-Mock-Stream") == "1"

        base_record: dict[str, Any] = {
            "ts": started,
            "event": "request",
            "request_id": request_id,
            "protocol": protocol,
            "host": original_host or self.headers.get("Host", ""),
            "path": path,
            "method": "POST",
            "pid": self.headers.get("X-Mock-Pid", ""),
            "process": self.headers.get("X-Mock-Process", ""),
            "original_model": meta.model,
            "routed_model": decision.model,
            "score": decision.score,
            "reason": decision.reason,
            "stream": stream,
            "message_count": meta.message_count,
            "prompt_chars": meta.prompt_chars,
            "tool_count": meta.tool_count,
            "tool_names": list(meta.tool_names),
            "capture_mode": self.headers.get("X-Mock-Capture-Mode", "unknown"),
            "tool_mode": self.state.tool_mode,
            "tool_name": tool_call.name if tool_call else "",
            "application": self.headers.get("X-Mock-App", ""),
            "application_source": self.headers.get("X-Mock-App-Source", ""),
            "application_confidence": self.headers.get("X-Mock-App-Confidence", ""),
            "launch_session_id": self.headers.get("X-Mock-Launch-Session", ""),
            "endpoint_id": self.headers.get("X-Mock-Endpoint-Id", ""),
            "decision": self.headers.get("X-Mock-Decision", ""),
            "strategy": self.headers.get("X-Mock-Strategy", ""),
            "selected_rule_id": self.headers.get("X-Mock-Rule-Id", ""),
            "provider": self.headers.get("X-Mock-Provider", ""),
            # Honest rewrite flag: the addon sends route_mode = decision
            # strategy ("keep"/"route"/…); a model rewrite happened for every
            # explicit non-keep mode, while the no-header default observes.
            "route_mode": effective_mode,
            "request_modified": effective_mode not in ("keep", ""),
            "status": 200,
        }

        headers = response_headers(decision, meta)
        headers["X-Mock-Request-Id"] = request_id

        if stream:
            self._stream_response(request_id, protocol, decision, meta, tool_call, base_record, headers)
        else:
            body = json.dumps(
                build_non_stream_response(protocol, decision, meta, tool_call),
                ensure_ascii=False,
                separators=(",", ":"),
            ).encode("utf-8")
            self.close_connection = True
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            for key, value in headers.items():
                self.send_header(key, value)
            self.end_headers()
            first_byte_at = time.time()
            disconnected = False
            try:
                self.wfile.write(body)
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, OSError):
                disconnected = True
            record = {
                **base_record,
                "duration_ms": round((time.time() - started) * 1000, 3),
                "ttft_ms": round((first_byte_at - started) * 1000, 3),
                "client_disconnected": disconnected,
                "bytes_sent": len(body),
                "tokens_in": estimate_tokens(meta.prompt_chars),
                "tokens_out": estimate_tokens(len(body)),
                "tokens_cached": 0,
                # These are locally generated estimates, never upstream usage:
                # they must be labelled as such (contract §1.10 usage.quality).
                "usage_quality": "estimated",
                "usage_method": "chars_per_4(non_stream_body)",
            }
            self.state.log.write(record)
            self.state.stats.record(record)

    def _stream_response(
        self,
        request_id: str,
        protocol: str,
        decision: Any,
        meta: Any,
        tool_call: Any,
        base_record: dict[str, Any],
        headers: dict[str, str],
    ) -> None:
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("X-Accel-Buffering", "no")
        self.send_header("Connection", "close")
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()

        disconnected = False
        bytes_sent = 0
        ttft_ms: float | None = None
        first_event_at: float | None = None
        try:
            for event in build_sse_events(protocol, decision, meta, tool_call):
                if first_event_at is None:
                    first_event_at = time.time()
                    ttft_ms = round((first_event_at - base_record["ts"]) * 1000, 3)
                self.wfile.write(event)
                self.wfile.flush()
                bytes_sent += len(event)
                if self.state.delay > 0:
                    time.sleep(self.state.delay)
        except (BrokenPipeError, ConnectionResetError, OSError):
            disconnected = True

        record = {
            **base_record,
            "request_id": request_id,
            "duration_ms": round((time.time() - base_record["ts"]) * 1000, 3),
            "ttft_ms": ttft_ms,
            "client_disconnected": disconnected,
            "bytes_sent": bytes_sent,
            "tokens_in": estimate_tokens(meta.prompt_chars),
            "tokens_out": estimate_tokens(bytes_sent),
            "tokens_cached": 0,
            # Locally generated estimates for an SSE stream (frame bytes, not
            # upstream usage): labelled estimated, never authoritative.
            "usage_quality": "estimated",
            "usage_method": "chars_per_4(prompt)+sse_bytes",
        }
        self.state.log.write(record)
        self.state.stats.record(record)


def make_handler(state: GatewayState) -> type[Handler]:
    return type("BoundHandler", (Handler,), {"state": state})


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Local mock LLM gateway")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--log", default=str(DEFAULT_LOG), help="metadata JSONL path; empty disables")
    parser.add_argument("--delay", type=float, default=0.02, help="delay between SSE events (seconds)")
    parser.add_argument("--tool-mode", choices=("off", "auto", "force"), default="auto")
    parser.add_argument("--max-body", type=int, default=32 * 1024 * 1024)
    parser.add_argument(
        "--ws-upstream-url",
        default="",
        help="Optional loopback HTTP SSE provider URL for WebSocket->SSE conversion.",
    )
    parser.add_argument("--pid-file", default="")
    parser.add_argument("--quiet", action="store_true")
    parser.add_argument(
        "--route-heuristic",
        action="store_true",
        help="opt-in TEST mode: content-based difficulty routing (decide()); "
        "the product path never enables it (ARCH §10)",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.host not in ("127.0.0.1", "::1", "localhost"):
        print("Refusing to bind outside loopback: the gateway must not be an open proxy.", file=sys.stderr)
        return 2

    log = JsonlLog(args.log or None)
    state = GatewayState(
        log,
        Stats(),
        max(0.0, args.delay),
        args.tool_mode,
        args.max_body,
        args.ws_upstream_url,
        route_heuristic=bool(args.route_heuristic),
    )
    server = ThreadingHTTPServer((args.host, args.port), make_handler(state))
    server.daemon_threads = True
    server.allow_reuse_address = True

    if args.pid_file:
        Path(args.pid_file).write_text(str(os.getpid()), encoding="utf-8")

    def shutdown(signum: int, frame: Any) -> None:  # noqa: ARG001
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)

    if not args.quiet:
        print(json.dumps({
            "event": "ready",
            "service": "agent-router-mock-gateway",
            "pid": os.getpid(),
            "host": args.host,
            "port": server.server_address[1],
            "tool_mode": args.tool_mode,
            "ws_upstream_url": args.ws_upstream_url,
        }, separators=(",", ":")), flush=True)

    try:
        server.serve_forever(poll_interval=0.2)
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
