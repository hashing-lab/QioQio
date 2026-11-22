"""Minimal stdlib WebSocket client used by the MVP tests.

It intentionally speaks RFC 6455 directly so the tests do not depend on a
third-party client and so the masked client-frame requirement is exercised.
"""

from __future__ import annotations

import base64
import json
import os
import socket
import struct
from typing import Any

from gateway.websocket import (
    OP_BINARY,
    OP_CLOSE,
    OP_CONTINUATION,
    OP_PING,
    OP_PONG,
    OP_TEXT,
    accept_key,
    encode_frame,
)


class WSClientError(Exception):
    pass


class WSClient:
    def __init__(
        self,
        host: str = "127.0.0.1",
        port: int = 8787,
        path: str = "/v1/responses",
        extra_headers: dict[str, str] | None = None,
    ):
        self.sock = socket.create_connection((host, port), timeout=10)
        self.sock.settimeout(10)
        self.rfile = self.sock.makefile("rb")
        self.key = base64.b64encode(os.urandom(16)).decode("ascii")
        self.handshake_headers: dict[str, str] = {}
        self.subprotocol = ""
        self._handshake(path, extra_headers or {})

    def _handshake(self, path: str, extra_headers: dict[str, str]) -> None:
        extra = "".join(f"{name}: {value}\r\n" for name, value in extra_headers.items())
        request = (
            f"GET {path} HTTP/1.1\r\n"
            "Host: 127.0.0.1\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {self.key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n"
            f"{extra}"
            "\r\n"
        ).encode("ascii")
        self.sock.sendall(request)
        raw = b""
        while b"\r\n\r\n" not in raw:
            chunk = self.rfile.read(1)
            if not chunk:
                raise WSClientError("EOF during handshake")
            raw += chunk
        head, _, rest = raw.partition(b"\r\n\r\n")
        lines = head.decode("iso-8859-1").split("\r\n")
        status = lines[0]
        if " 101 " not in status:
            raise WSClientError(f"handshake failed: {status}")
        headers: dict[str, str] = {}
        for line in lines[1:]:
            name, _, value = line.partition(":")
            headers[name.strip().lower()] = value.strip()
        if headers.get("sec-websocket-accept") != accept_key(self.key):
            raise WSClientError("bad Sec-WebSocket-Accept")
        if headers.get("sec-websocket-extensions"):
            raise WSClientError("gateway unexpectedly negotiated an extension")
        self.handshake_headers = headers
        self.subprotocol = headers.get("sec-websocket-protocol", "")
        self._buf = rest

    def _read_exact(self, count: int) -> bytes:
        while len(self._buf) < count:
            chunk = self.rfile.read(count - len(self._buf))
            if not chunk:
                raise WSClientError("EOF")
            self._buf += chunk
        data, self._buf = self._buf[:count], self._buf[count:]
        return data

    def recv_frame(self) -> tuple[bool, int, bytes]:
        header = self._read_exact(2)
        first, second = header[0], header[1]
        fin = bool(first & 0x80)
        opcode = first & 0x0F
        masked = bool(second & 0x80)
        length = second & 0x7F
        if length == 126:
            length = struct.unpack("!H", self._read_exact(2))[0]
        elif length == 127:
            length = struct.unpack("!Q", self._read_exact(8))[0]
        if masked:
            raise WSClientError("server frames must not be masked")
        payload = self._read_exact(length) if length else b""
        return fin, opcode, payload

    def recv_message(self) -> tuple[int, bytes]:
        buffer = b""
        opcode: int | None = None
        while True:
            fin, current, payload = self.recv_frame()
            if current == OP_PING:
                self.send_frame(OP_PONG, payload)
                continue
            if current == OP_PONG:
                continue
            if current == OP_CLOSE:
                return OP_CLOSE, payload
            if current == OP_CONTINUATION:
                buffer += payload
            else:
                opcode = current
                buffer = payload
            if fin:
                assert opcode is not None
                return opcode, buffer

    def recv_json(self) -> dict[str, Any]:
        opcode, payload = self.recv_message()
        if opcode != OP_TEXT:
            raise WSClientError(f"expected text frame, got opcode {opcode}")
        return json.loads(payload.decode("utf-8"))

    def recv_until(self, event_type: str, limit: int = 200) -> tuple[dict[str, Any], list[dict[str, Any]]]:
        events: list[dict[str, Any]] = []
        for _ in range(limit):
            event = self.recv_json()
            events.append(event)
            if event.get("type") == event_type:
                return event, events
        raise WSClientError(f"did not receive {event_type}: {[e.get('type') for e in events]}")

    def send_frame(self, opcode: int, payload: bytes = b"") -> None:
        self.sock.sendall(encode_frame(opcode, payload, mask=True))

    def send_json(self, payload: dict[str, Any]) -> None:
        self.send_frame(OP_TEXT, json.dumps(payload, separators=(",", ":")).encode("utf-8"))

    def send_ping(self, payload: bytes = b"ping") -> None:
        self.send_frame(OP_PING, payload)

    def send_close(self, code: int = 1000, reason: str = "done") -> None:
        self.send_frame(OP_CLOSE, struct.pack("!H", code) + reason.encode("utf-8"))

    def wait_pong(self, payload: bytes = b"ping") -> bytes:
        for _ in range(20):
            fin, opcode, body = self.recv_frame()
            if opcode == OP_PONG:
                return body
        raise WSClientError("no pong")

    def close(self) -> None:
        try:
            self.sock.close()
        finally:
            try:
                self.rfile.close()
            except OSError:
                pass
