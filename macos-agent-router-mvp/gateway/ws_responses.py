"""OpenAI Responses API over WebSocket for the local mock gateway.

The wire protocol implemented here is the one Codex 0.171.0 actually uses
(``codex-rs/codex-api/src/endpoint/responses_websocket.rs``):

  client -> {"type":"response.create", ...}
  server -> response.created / output_item.* / output_text.* / completed
  client -> {"type":"response.interrupt","response_id":"...","mode":"..."}
  server -> response.interrupt.accepted + response.incomplete

Transport conversion is selectable.  In the default mode the gateway builds
the event sequence locally.  With ``ws_upstream_url`` it converts the client's
WebSocket turn into an HTTP POST with an SSE response, parses that SSE stream,
and forwards each JSON event as a WebSocket text frame.  The Codex client still
sees only WebSocket.
"""

from __future__ import annotations

import http.client
import json
import queue
import threading
import time
import uuid
from collections import deque
from dataclasses import dataclass, field
from typing import Any
from urllib.parse import urlsplit

from capture.llm import OPENAI_RESPONSES, extract_request_metadata
from gateway.protocols import (
    WS_TOOL_COMMAND,
    build_responses_warmup_events,
    build_responses_ws_events,
    make_tool_call,
)
from gateway.routing import decide
from gateway.websocket import OP_TEXT, Message, WebSocketClosed, WebSocketConnection, WebSocketError, WebSocketProtocolError


@dataclass
class WSWatermark:
    connected_at: float = field(default_factory=time.time)
    events_sent: int = 0
    event_types: list[str] = field(default_factory=list)


class ResponsesWebSocketSession:
    def __init__(
        self,
        conn: WebSocketConnection,
        state: Any,
        *,
        original_host: str,
        path: str,
        pid: str = "",
        process: str = "",
        capture_mode: str = "unknown",
        gateway: str = "",
        application: str = "",
        application_source: str = "",
        application_confidence: str = "",
        launch_session_id: str = "",
        endpoint_id: str = "",
        decision: str = "",
        requested_model: str = "",
        route_mode: str = "",
    ):
        self.conn = conn
        self.state = state
        self.original_host = original_host
        self.path = path
        self.pid = pid
        self.process = process
        self.capture_mode = capture_mode
        self.gateway = gateway
        self.application = application
        self.application_source = application_source
        self.application_confidence = application_confidence
        self.launch_session_id = launch_session_id
        self.endpoint_id = endpoint_id
        self.decision = decision
        self.requested_model = requested_model
        self.route_mode = route_mode
        self.pending: deque[Message] = deque()
        self.stop = threading.Event()
        self.active_response_id: str | None = None
        self.last_response_id: str | None = None
        self.watermark = WSWatermark()
        self._disconnect_logged = False

    # -- logging ---------------------------------------------------------

    def _write(self, record: dict[str, Any]) -> None:
        self.state.log.write(record)

    def _base(self) -> dict[str, Any]:
        return {
            "protocol": OPENAI_RESPONSES,
            "host": self.original_host,
            "path": self.path.split("?", 1)[0],
            "pid": self.pid,
            "process": self.process,
            "capture_mode": self.capture_mode,
            "gateway": self.gateway,
            "transport": "websocket",
            "application": self.application,
            "application_source": self.application_source,
            "application_confidence": self.application_confidence,
            "launch_session_id": self.launch_session_id,
            "endpoint_id": self.endpoint_id,
            "decision": self.decision,
        }

    def _record_connection(self) -> None:
        if self.capture_mode == "local":
            interception = "transparent"
        elif self.capture_mode == "proxy":
            interception = "explicit_proxy"
        else:
            interception = "direct"
        self._write(
            {
                "ts": time.time(),
                "event": "websocket_connected",
                **self._base(),
                "interception": interception,
                "upstream": getattr(self.state, "ws_upstream_url", "") or "local_mock",
                "status": 101,
            }
        )

    def _record_disconnect(self, code: int | None, reason: str) -> None:
        self._write(
            {
                "ts": time.time(),
                "event": "websocket_disconnected",
                **self._base(),
                "status": 200 if code in (1000, 1001, 1005, None) else 1011,
                "close_code": code,
                "duration_ms": round((time.time() - self.watermark.connected_at) * 1000, 3),
                "error": "" if code in (1000, 1001, 1005, None) else reason[:200],
            }
        )

    # -- lifecycle -------------------------------------------------------

    def run(self) -> None:
        self._record_connection()
        events = self.conn.start_reader()
        try:
            while not self.stop.is_set() and not self.conn.closed.is_set():
                try:
                    item = self.pending.popleft() if self.pending else events.get(timeout=0.5)
                except queue.Empty:
                    continue
                kind, value = item
                if kind == "message":
                    self._handle_message(value)
                elif kind == "close":
                    self._record_disconnect(getattr(value, "code", None), getattr(value, "reason", ""))
                    self._disconnect_logged = True
                    return
                elif kind == "error":
                    self._write(
                        {
                            "ts": time.time(),
                            "event": "websocket_error",
                            **self._base(),
                            "status": 1011,
                            "error": str(value)[:300],
                        }
                    )
                    self.conn.close(1011, "websocket error")
                    return
        finally:
            try:
                self.conn.close(1000, "server shutdown")
            except WebSocketError:
                pass
            if not self._disconnect_logged:
                self._record_disconnect(self.conn.close_code, self.conn.close_reason)
                self._disconnect_logged = True

    def _handle_message(self, message: Message) -> None:
        if message.opcode != OP_TEXT:
            self.conn.close(1003, "binary messages are not supported")
            self.stop.set()
            return
        try:
            payload = json.loads(message.text())
        except (json.JSONDecodeError, WebSocketProtocolError) as exc:
            self._write(
                {
                    "ts": time.time(),
                    "event": "websocket_error",
                    **self._base(),
                    "status": 400,
                    "error": f"invalid JSON: {exc}"[:300],
                }
            )
            self.conn.send_json(
                {
                    "type": "error",
                    "error": {"type": "invalid_request_error", "message": "invalid JSON message"},
                }
            )
            return
        if not isinstance(payload, dict):
            self.conn.send_json(
                {
                    "type": "error",
                    "error": {"type": "invalid_request_error", "message": "expected a JSON object"},
                }
            )
            return

        kind = payload.get("type")
        if kind == "response.create":
            self._handle_create(payload)
        elif kind == "response.interrupt":
            self._handle_idle_interrupt(payload)
        else:
            self._write(
                {
                    "ts": time.time(),
                    "event": "websocket_error",
                    **self._base(),
                    "status": 400,
                    "error": f"unsupported message type: {kind!r}"[:300],
                }
            )
            self.conn.send_json(
                {
                    "type": "error",
                    "error": {
                        "type": "invalid_request_error",
                        "message": f"unsupported message type: {kind!r}",
                    },
                }
            )

    # -- requests --------------------------------------------------------

    def _handle_create(self, payload: dict[str, Any]) -> None:
        request_id = uuid.uuid4().hex[:16]
        started = time.time()
        meta = extract_request_metadata(OPENAI_RESPONSES, payload)
        from gateway.routing import RouteDecision

        route_mode = str(getattr(self, "route_mode", "") or "").lower()
        if route_mode == "keep":
            # Canonical keep: answer with the ORIGINAL model, never rewrite.
            decision = RouteDecision(
                model=meta.model or "original-model-unknown",
                score=0.0,
                reason="keep_original",
            )
        elif self.requested_model:
            decision = RouteDecision(
                model=self.requested_model,
                score=0.0,
                reason="rule_model_selection",
            )
        elif getattr(self.state, "route_heuristic", False):
            # Opt-in test mode only (--route-heuristic); see mock_gateway.
            decision = decide(meta)
        else:
            # ARCH §10: no automatic difficulty routing on the product path —
            # a call without routing headers observes (keeps the original).
            decision = RouteDecision(
                model=meta.model or "original-model-unknown",
                score=0.0,
                reason="no_route_headers_keep_original",
            )
        generate = payload.get("generate", True)
        warmup = generate is False
        previous_response_id = str(payload.get("previous_response_id") or "")
        tool_call = None
        if not warmup and not getattr(self.state, "ws_upstream_url", ""):
            tool_call = make_tool_call(
                meta,
                payload,
                self.state.tool_mode,
                command=WS_TOOL_COMMAND,
            )

        base = {
            "ts": started,
            "event": "websocket_request",
            "request_id": request_id,
            **self._base(),
            "message_type": "response.create",
            "original_model": meta.model,
            "routed_model": decision.model,
            "score": decision.score,
            "reason": decision.reason,
            "stream": True,
            "message_count": meta.message_count,
            "prompt_chars": meta.prompt_chars,
            "tool_count": meta.tool_count,
            "tool_names": list(meta.tool_names),
            "tool_name": tool_call.name if tool_call else "",
            "generate": bool(generate),
            "previous_response_id": previous_response_id,
            "status": 200,
        }
        self._write(base)

        if warmup:
            events = build_responses_warmup_events()
        elif getattr(self.state, "ws_upstream_url", ""):
            self._stream_from_upstream(request_id, started, base, payload, decision)
            return
        else:
            events = build_responses_ws_events(decision, meta, tool_call)

        response_id = ""
        if events:
            response = events[0].get("response")
            if isinstance(response, dict):
                response_id = str(response.get("id") or "")
        self.active_response_id = response_id or None
        self.last_response_id = response_id or self.last_response_id

        sent = 0
        interrupted = False
        try:
            for event in events:
                if self._drain_control(response_id):
                    interrupted = True
                    break
                self.conn.send_json(event)
                sent += 1
                self.watermark.events_sent += 1
                self.watermark.event_types.append(str(event.get("type") or ""))
                if self.state.delay > 0:
                    time.sleep(self.state.delay)
            if interrupted:
                self.conn.send_json(
                    {
                        "type": "response.incomplete",
                        "response": {
                            "id": response_id,
                            "object": "response",
                            "status": "incomplete",
                            "incomplete_details": {"reason": "interrupted"},
                            "output": [],
                            "end_turn": False,
                        },
                    }
                )
        except WebSocketClosed:
            self._record_response(
                base, request_id, started, sent, interrupted, disconnected=True, response_id=response_id
            )
            self.stop.set()
            return
        except (BrokenPipeError, OSError):
            self._record_response(
                base, request_id, started, sent, interrupted, disconnected=True, response_id=response_id
            )
            self.stop.set()
            return

        self.active_response_id = None
        self._record_response(
            base, request_id, started, sent, interrupted, disconnected=False, response_id=response_id
        )

    def _record_response(
        self,
        base: dict[str, Any],
        request_id: str,
        started: float,
        sent: int,
        interrupted: bool,
        *,
        disconnected: bool,
        response_id: str = "",
    ) -> None:
        record = {
            "ts": time.time(),
            "event": "websocket_response",
            **self._base(),
            "request_id": request_id,
            "message_type": "response.create",
            "original_model": base.get("original_model", ""),
            "routed_model": base.get("routed_model", ""),
            "score": base.get("score", 0.0),
            "reason": base.get("reason", ""),
            "stream": True,
            "status": 200,
            "event_type": "response.incomplete" if interrupted else "response.completed",
            "response_id": response_id,
            "events_sent": sent,
            "interrupted": interrupted,
            "client_disconnected": disconnected,
            "duration_ms": round((time.time() - started) * 1000, 3),
            "pid": self.pid,
            "process": self.process,
        }
        self._write(record)
        self.state.stats.record(record)

    # -- interrupt -------------------------------------------------------

    def _drain_control(self, active_response_id: str) -> bool:
        """Read queued client messages while streaming.

        Returns True when the active response was interrupted.  A new
        ``response.create`` received during streaming is deferred.
        """

        interrupted = False
        while True:
            try:
                kind, value = self.conn.events.get_nowait()
            except queue.Empty:
                break
            if kind == "close":
                self.stop.set()
                return False
            if kind == "error":
                self.stop.set()
                return False
            if not isinstance(value, Message) or value.opcode != OP_TEXT:
                continue
            try:
                payload = json.loads(value.text())
            except (json.JSONDecodeError, WebSocketProtocolError):
                continue
            if not isinstance(payload, dict):
                continue
            message_type = payload.get("type")
            if message_type == "response.interrupt":
                response_id = str(payload.get("response_id") or "")
                if active_response_id and response_id == active_response_id:
                    self.conn.send_json(
                        {"type": "response.interrupt.accepted", "response_id": response_id}
                    )
                    interrupted = True
                    self._write(
                        {
                            "ts": time.time(),
                            "event": "websocket_interrupt",
                            **self._base(),
                            "message_type": "response.interrupt",
                            "response_id": response_id,
                            "status": 200,
                        }
                    )
                elif active_response_id:
                    self.conn.send_json(
                        {"type": "response.interrupt.failed", "response_id": response_id}
                    )
            elif message_type == "response.create":
                self.pending.append(value)
            else:
                self._write(
                    {
                        "ts": time.time(),
                        "event": "websocket_error",
                        **self._base(),
                        "status": 400,
                        "error": f"unsupported message type: {message_type!r}"[:300],
                    }
                )
        return interrupted

    def _handle_idle_interrupt(self, payload: dict[str, Any]) -> None:
        response_id = str(payload.get("response_id") or "")
        # A late interrupt after completion is ignored by Codex's own mock
        # server; do the same rather than inventing a new turn.
        if response_id and response_id == self.last_response_id:
            self._write(
                {
                    "ts": time.time(),
                    "event": "websocket_interrupt",
                    **self._base(),
                    "message_type": "response.interrupt",
                    "response_id": response_id,
                    "status": 409,
                    "error": "late_interrupt",
                }
            )
            return
        self.conn.send_json(
            {"type": "response.interrupt.failed", "response_id": response_id}
        )

    # -- WebSocket -> HTTP SSE conversion --------------------------------

    def _stream_from_upstream(
        self,
        request_id: str,
        started: float,
        base: dict[str, Any],
        payload: dict[str, Any],
        decision: Any,
    ) -> None:
        upstream_url = str(getattr(self.state, "ws_upstream_url", "") or "")
        parts = urlsplit(upstream_url)
        if parts.scheme != "http" or not parts.hostname:
            self._send_failed("", "invalid upstream URL")
            self._record_response(base, request_id, started, 0, False, disconnected=False)
            return

        outgoing = dict(payload)
        outgoing["stream"] = True
        body = json.dumps(outgoing, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        events: queue.Queue[tuple[str, Any]] = queue.Queue(maxsize=64)
        stop = threading.Event()
        holder: dict[str, Any] = {}

        def reader() -> None:
            conn: http.client.HTTPConnection | None = None
            response: http.client.HTTPResponse | None = None
            try:
                conn = http.client.HTTPConnection(
                    parts.hostname or "127.0.0.1",
                    parts.port or 80,
                    timeout=30,
                )
                headers = {
                    "Content-Type": "application/json",
                    "Accept": "text/event-stream",
                    "X-Mock-Protocol": OPENAI_RESPONSES,
                }
                conn.request("POST", parts.path or "/v1/responses", body=body, headers=headers)
                response = conn.getresponse()
                holder["conn"] = conn
                holder["response"] = response
                if response.status != 200:
                    events.put(("error", f"upstream HTTP {response.status}"))
                    return
                route = response.getheader("x-mock-route", "")
                events.put(("route", route))
                data_lines: list[str] = []
                while not stop.is_set():
                    raw = response.readline()
                    if not raw:
                        break
                    line = raw.decode("utf-8", "replace").rstrip("\r\n")
                    if not line:
                        if data_lines:
                            data = "\n".join(data_lines)
                            data_lines.clear()
                            if data and data != "[DONE]":
                                try:
                                    event = json.loads(data)
                                except json.JSONDecodeError:
                                    events.put(("error", "upstream sent invalid SSE JSON"))
                                    return
                                if isinstance(event, dict):
                                    events.put(("event", event))
                        continue
                    if line.startswith(":"):
                        continue
                    if line.startswith("data:"):
                        data_lines.append(line[5:].lstrip())
                if data_lines:
                    data = "\n".join(data_lines)
                    if data and data != "[DONE]":
                        try:
                            event = json.loads(data)
                        except json.JSONDecodeError:
                            pass
                        else:
                            if isinstance(event, dict):
                                events.put(("event", event))
                events.put(("end", None))
            except (OSError, http.client.HTTPException, ValueError) as exc:
                if not stop.is_set():
                    events.put(("error", str(exc)))
            finally:
                try:
                    if response is not None:
                        response.close()
                except OSError:
                    pass
                try:
                    if conn is not None:
                        conn.close()
                except OSError:
                    pass

        thread = threading.Thread(target=reader, name="agent-router-ws-upstream", daemon=True)
        thread.start()

        sent = 0
        interrupted = False
        route = decision.model
        response_id = ""
        terminal = False
        try:
            while not self.stop.is_set():
                try:
                    kind, value = events.get(timeout=0.2)
                except queue.Empty:
                    if not thread.is_alive():
                        break
                    if self._drain_control(response_id or self.active_response_id or ""):
                        interrupted = True
                        stop.set()
                        break
                    continue
                if kind == "route":
                    route = str(value or route)
                    continue
                if kind == "error":
                    self._send_failed(response_id, str(value))
                    terminal = True
                    break
                if kind == "end":
                    break
                event = value
                event_type = str(event.get("type") or "")
                if event_type == "response.created":
                    response = event.get("response")
                    if isinstance(response, dict):
                        response_id = str(response.get("id") or "")
                        self.active_response_id = response_id or None
                        self.last_response_id = response_id or self.last_response_id
                if self._drain_control(response_id):
                    interrupted = True
                    stop.set()
                    break
                self.conn.send_json(event)
                sent += 1
                self.watermark.events_sent += 1
                self.watermark.event_types.append(event_type)
                if event_type in ("response.completed", "response.incomplete", "response.failed"):
                    terminal = True
                if self.state.delay > 0:
                    time.sleep(self.state.delay)
            if interrupted:
                self.conn.send_json(
                    {
                        "type": "response.incomplete",
                        "response": {
                            "id": response_id,
                            "object": "response",
                            "status": "incomplete",
                            "incomplete_details": {"reason": "interrupted"},
                            "output": [],
                            "end_turn": False,
                        },
                    }
                )
            elif not terminal and not self.stop.is_set():
                self._send_failed(response_id, "upstream stream ended before response.completed")
        except (WebSocketClosed, OSError):
            self._record_response(
                base, request_id, started, sent, interrupted, disconnected=True, response_id=response_id
            )
            self.stop.set()
            return
        finally:
            stop.set()
            try:
                response = holder.get("response")
                if response is not None:
                    response.close()
                conn = holder.get("conn")
                if conn is not None:
                    conn.close()
            except OSError:
                pass

        self.active_response_id = None
        record = {
            "ts": time.time(),
            "event": "websocket_response",
            **self._base(),
            "request_id": request_id,
            "message_type": "response.create",
            "original_model": base.get("original_model", ""),
            "routed_model": route,
            "stream": True,
            "status": 200,
            "event_type": "response.incomplete" if interrupted else "response.completed",
            "response_id": response_id,
            "events_sent": sent,
            "interrupted": interrupted,
            "client_disconnected": False,
            "duration_ms": round((time.time() - started) * 1000, 3),
            "pid": self.pid,
            "process": self.process,
            "tool_mode": "upstream_sse",
        }
        self._write(record)
        self.state.stats.record(record)

    def _send_failed(self, response_id: str, message: str) -> None:
        try:
            self.conn.send_json(
                {
                    "type": "response.failed",
                    "response": {
                        "id": response_id or f"resp_ws_error_{uuid.uuid4().hex[:8]}",
                        "object": "response",
                        "status": "failed",
                        "error": {"code": "server_error", "message": message[:300]},
                        "output": [],
                    },
                }
            )
        except (WebSocketClosed, OSError):
            self.stop.set()
