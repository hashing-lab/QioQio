"""Small RFC 6455 server-side WebSocket implementation.

This module deliberately uses only the Python standard library.  The MVP needs
text frames, fragmentation, ping/pong and a correct close handshake; it does
not need an async framework or a third-party WebSocket dependency.

The gateway never negotiates ``permessage-deflate``.  Declining the extension
is legal, keeps the implementation auditable, and avoids a compression bomb
surface on a locally reachable port.
"""

from __future__ import annotations

import base64
import hashlib
import queue
import socket
import struct
import threading
from dataclasses import dataclass
from typing import Any, BinaryIO

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
SUPPORTED_VERSION = "13"

OP_CONTINUATION = 0x0
OP_TEXT = 0x1
OP_BINARY = 0x2
OP_CLOSE = 0x8
OP_PING = 0x9
OP_PONG = 0xA

CONTROL_OPCODES = frozenset({OP_CLOSE, OP_PING, OP_PONG})
DATA_OPCODES = frozenset({OP_CONTINUATION, OP_TEXT, OP_BINARY})


class WebSocketError(Exception):
    """Base class for framing and connection errors."""


class WebSocketProtocolError(WebSocketError):
    def __init__(self, message: str, code: int = 1002):
        super().__init__(message)
        self.code = code


class WebSocketClosed(WebSocketError):
    def __init__(self, code: int = 1000, reason: str = ""):
        super().__init__(f"websocket closed: {code} {reason}".strip())
        self.code = code
        self.reason = reason


def accept_key(client_key: str) -> str:
    digest = hashlib.sha1((client_key + WS_GUID).encode("ascii")).digest()
    return base64.b64encode(digest).decode("ascii")


def _connection_tokens(value: str) -> set[str]:
    return {token.strip().lower() for token in value.split(",") if token.strip()}


def is_websocket_upgrade(headers: Any) -> bool:
    upgrade = str(headers.get("Upgrade", "") or "").lower()
    connection = _connection_tokens(str(headers.get("Connection", "") or ""))
    return upgrade == "websocket" and "upgrade" in connection


def encode_frame(
    opcode: int,
    payload: bytes = b"",
    *,
    fin: bool = True,
    mask: bool = False,
) -> bytes:
    """Encode a single unmasked (server) or masked (test client) frame."""

    if opcode in CONTROL_OPCODES and (not fin or len(payload) > 125):
        raise WebSocketProtocolError("invalid control frame")
    first = (0x80 if fin else 0) | (opcode & 0x0F)
    length = len(payload)
    mask_bit = 0x80 if mask else 0
    if length < 126:
        header = struct.pack("!BB", first, mask_bit | length)
    elif length < 65536:
        header = struct.pack("!BBH", first, mask_bit | 126, length)
    else:
        header = struct.pack("!BBQ", first, mask_bit | 127, length)
    if not mask:
        return header + payload
    mask_key = b"\x01\x02\x03\x04"
    masked = bytes(byte ^ mask_key[index % 4] for index, byte in enumerate(payload))
    return header + mask_key + masked


@dataclass(frozen=True)
class Message:
    opcode: int
    payload: bytes

    @property
    def is_text(self) -> bool:
        return self.opcode == OP_TEXT

    def text(self) -> str:
        try:
            return self.payload.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise WebSocketProtocolError("invalid UTF-8 in text frame", 1007) from exc


class WebSocketConnection:
    """One upgraded connection.

    A single reader thread is used by the Responses session so it can observe
    ``response.interrupt`` while it is streaming events.  Sending is guarded by
    a lock because the reader replies to pings.
    """

    def __init__(
        self,
        rfile: BinaryIO,
        wfile: BinaryIO,
        sock: socket.socket,
        *,
        max_message: int = 40 * 1024 * 1024,
        queue_size: int = 32,
    ):
        self.rfile = rfile
        self.wfile = wfile
        self.sock = sock
        self.max_message = max_message
        self.queue_size = queue_size
        self.closed = threading.Event()
        self._send_lock = threading.Lock()
        self._queue: queue.Queue[tuple[str, Any]] = queue.Queue(maxsize=queue_size)
        self._reader: threading.Thread | None = None
        self.close_code: int | None = None
        self.close_reason = ""

    # -- framing ---------------------------------------------------------

    def _read_exact(self, count: int) -> bytes:
        data = self.rfile.read(count)
        if data is None or len(data) != count:
            raise WebSocketClosed(1006, "unexpected EOF")
        return data

    def read_frame(self) -> tuple[bool, int, bytes]:
        header = self._read_exact(2)
        first, second = header[0], header[1]
        fin = bool(first & 0x80)
        rsv = first & 0x70
        opcode = first & 0x0F
        masked = bool(second & 0x80)
        length = second & 0x7F

        if rsv:
            raise WebSocketProtocolError("RSV bits set without a negotiated extension")
        if length == 126:
            length = struct.unpack("!H", self._read_exact(2))[0]
        elif length == 127:
            length = struct.unpack("!Q", self._read_exact(8))[0]
            if length & (1 << 63):
                raise WebSocketProtocolError("invalid 64-bit payload length")
        if length > self.max_message:
            raise WebSocketProtocolError("websocket message too large", 1009)
        if opcode in CONTROL_OPCODES:
            if not fin or length > 125:
                raise WebSocketProtocolError("fragmented or oversized control frame")
        elif opcode not in DATA_OPCODES:
            raise WebSocketProtocolError(f"unknown opcode {opcode}")

        mask_key = b""
        if masked:
            mask_key = self._read_exact(4)
        elif opcode in DATA_OPCODES:
            # RFC 6455 section 5.1: clients MUST mask frames.
            raise WebSocketProtocolError("unmasked client data frame")

        payload = self._read_exact(length) if length else b""
        if masked and payload:
            payload = bytes(byte ^ mask_key[index % 4] for index, byte in enumerate(payload))
        return fin, opcode, payload

    def recv_message(self) -> Message:
        buffer = bytearray()
        message_opcode: int | None = None
        while True:
            fin, opcode, payload = self.read_frame()
            if opcode == OP_CLOSE:
                code, reason = _parse_close(payload)
                self.close_code = code
                self.close_reason = reason
                self._send_close(code, reason)
                raise WebSocketClosed(code, reason)
            if opcode == OP_PING:
                self.send_frame(OP_PONG, payload)
                continue
            if opcode == OP_PONG:
                continue
            if opcode == OP_CONTINUATION:
                if message_opcode is None:
                    raise WebSocketProtocolError("continuation without an initial frame")
                buffer.extend(payload)
            else:
                if message_opcode is not None:
                    raise WebSocketProtocolError("new data frame during fragmentation")
                message_opcode = opcode
                buffer.extend(payload)
            if len(buffer) > self.max_message:
                raise WebSocketProtocolError("websocket message too large", 1009)
            if fin:
                assert message_opcode is not None
                return Message(message_opcode, bytes(buffer))

    # -- sending ---------------------------------------------------------

    def send_frame(self, opcode: int, payload: bytes = b"") -> None:
        if self.closed.is_set():
            return
        frame = encode_frame(opcode, payload, mask=False)
        with self._send_lock:
            try:
                self.wfile.write(frame)
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, OSError) as exc:
                self.closed.set()
                raise WebSocketClosed(1006, f"send failed: {exc}") from exc

    def send_text(self, text: str) -> None:
        self.send_frame(OP_TEXT, text.encode("utf-8"))

    def send_json(self, payload: dict[str, Any]) -> None:
        import json

        self.send_text(json.dumps(payload, ensure_ascii=False, separators=(",", ":")))

    def send_ping(self, payload: bytes = b"agent-router") -> None:
        self.send_frame(OP_PING, payload)

    def _send_close(self, code: int = 1000, reason: str = "") -> None:
        if self.closed.is_set():
            return
        body = struct.pack("!H", code) + reason.encode("utf-8")[:123]
        try:
            self.send_frame(OP_CLOSE, body)
        finally:
            self.closed.set()

    def close(self, code: int = 1000, reason: str = "") -> None:
        self._send_close(code, reason)
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass

    # -- reader thread ---------------------------------------------------

    def start_reader(self) -> queue.Queue[tuple[str, Any]]:
        if self._reader is not None:
            return self._queue

        def run() -> None:
            try:
                while not self.closed.is_set():
                    message = self.recv_message()
                    self._put(("message", message))
            except WebSocketClosed as exc:
                self._put(("close", exc))
            except WebSocketProtocolError as exc:
                self._put(("error", exc))
                try:
                    self._send_close(exc.code, str(exc)[:120])
                except WebSocketError:
                    pass
            except (OSError, ValueError) as exc:
                self._put(("error", exc))
            finally:
                self.closed.set()

        self._reader = threading.Thread(target=run, name="agent-router-ws-reader", daemon=True)
        self._reader.start()
        return self._queue

    def _put(self, item: tuple[str, Any]) -> None:
        try:
            self._queue.put(item, timeout=2.0)
        except queue.Full:
            self.closed.set()

    @property
    def events(self) -> queue.Queue[tuple[str, Any]]:
        return self._queue


def _parse_close(payload: bytes) -> tuple[int, str]:
    if not payload:
        return 1000, ""
    if len(payload) == 1:
        raise WebSocketProtocolError("invalid close frame payload")
    code = struct.unpack("!H", payload[:2])[0]
    reason = payload[2:].decode("utf-8", "replace")
    return code, reason
