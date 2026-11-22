"""Stage 2 tests for the local proxy frontend (router/frontend.py).

Everything runs against in-process mock origins, a dummy Clash-style HTTP
proxy and a dummy SOCKS5 upstream on loopback.  No real provider, no real
system proxy, no TLS interception.

Covers the stage 2 acceptance list (prompts/03_STAGE_2_PROXY_FRONTEND.md G):
plain HTTP, CONNECT, raw tunnel, known-LLM-host MITM with private token, SSE
chunking, WebSocket frames/ping-pong/close/subprotocol, large/slow body,
client cancel, upstream disconnect, TLS verification, proxy loop detection,
gateway-down passthrough and connection attribution.
"""

from __future__ import annotations

import base64
import json
import socket
import ssl
import struct
import subprocess
import threading
import time
from contextlib import contextmanager
from pathlib import Path
from socketserver import BaseRequestHandler, ThreadingTCPServer

from gateway.websocket import (
    OP_BINARY,
    OP_CLOSE,
    OP_PING,
    OP_PONG,
    OP_TEXT,
    accept_key,
    encode_frame,
)
from router.endpoints import DEFAULT_DATA
from router.frontend import (
    FrontendConfig,
    FrontendRuntime,
    _host_port,
    _is_loopback_host,
    _parse_reserved_ports,
    make_server,
)
from router.process_info import ProcessInfo

TEST_TOKEN = "internal-test-token"


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def recv_exact(sock: socket.socket, count: int) -> bytes:
    data = b""
    while len(data) < count:
        chunk = sock.recv(count - len(data))
        if not chunk:
            raise ConnectionError("EOF")
        data += chunk
    return data


def read_http_head(sock: socket.socket) -> tuple[bytes, bytes]:
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            break
        buf += chunk
    head, _, rest = buf.partition(b"\r\n\r\n")
    return head + b"\r\n\r\n", rest


def read_full_response(sock: socket.socket, head: bytes, rest: bytes) -> bytes:
    """Read the response body to its Content-Length (head bytes may carry part)."""
    headers = parse_head(head)[1]
    length = int(header(headers, "content-length") or 0)
    body = rest
    while len(body) < length:
        chunk = sock.recv(65536)
        if not chunk:
            break
        body += chunk
    return body


def parse_head(head: bytes) -> tuple[str, list[tuple[str, str]]]:
    lines = head.decode("iso-8859-1").split("\r\n")
    headers = []
    for line in lines[1:]:
        if not line:
            continue
        name, _, value = line.partition(":")
        headers.append((name.strip(), value.strip()))
    return lines[0], headers


def header(headers: list[tuple[str, str]], name: str) -> str:
    wanted = name.lower()
    for key, value in headers:
        if key.lower() == wanted:
            return value
    return ""


def decode_app_header(value: str) -> dict:
    padded = value + "=" * (-len(value) % 4)
    return json.loads(base64.urlsafe_b64decode(padded.encode("ascii")).decode("utf-8"))


def relay_bidirectional(a: socket.socket, b: socket.socket, join_timeout: float = 10.0) -> None:
    def one(src: socket.socket, dst: socket.socket) -> None:
        try:
            while True:
                data = src.recv(65536)
                if not data:
                    break
                dst.sendall(data)
        except OSError:
            pass
        finally:
            try:
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    threads = [
        threading.Thread(target=one, args=(a, b), daemon=True),
        threading.Thread(target=one, args=(b, a), daemon=True),
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(join_timeout)
    for sock in (a, b):
        try:
            sock.close()
        except OSError:
            pass


def start_server(server: ThreadingTCPServer) -> threading.Thread:
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return thread


def stop_server(server: ThreadingTCPServer, thread: threading.Thread) -> None:
    server.shutdown()
    server.server_close()
    thread.join(5)


# -- mock origin (plain HTTP) -------------------------------------------------


class OriginHandler(BaseRequestHandler):
    def handle(self) -> None:
        server = self.server
        sock = self.request
        if server.mode == "raw_echo":
            # Opaque byte echo for raw CONNECT tunnels (TLS would live here).
            try:
                while True:
                    data = sock.recv(65536)
                    if not data:
                        return
                    sock.sendall(data)
            except OSError:
                return
        head, rest = read_http_head(sock)
        request_line, headers = parse_head(head)
        length = int(header(headers, "content-length") or 0)
        body = rest
        while len(body) < length:
            chunk = sock.recv(65536)
            if not chunk:
                break
            body += chunk
        with server.lock:
            server.requests.append((request_line, headers, body))
        mode = server.mode
        if mode == "sse":
            sock.sendall(
                b"HTTP/1.1 200 OK\r\n"
                b"Content-Type: text/event-stream\r\n"
                b"Transfer-Encoding: chunked\r\n\r\n"
            )
            for index in range(4):
                payload = f"data: chunk-{index}\n\n".encode()
                sock.sendall(f"{len(payload):x}\r\n".encode() + payload + b"\r\n")
                time.sleep(0.3)
            sock.sendall(b"0\r\n\r\n")
        elif mode == "dribble":
            total = 200_000
            sock.sendall(f"HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n".encode())
            sent = 0
            while sent < total:
                n = min(2048, total - sent)
                try:
                    sock.sendall(b"x" * n)
                except OSError:
                    break
                sent += n
                time.sleep(0.02)
        else:  # echo
            response = json.dumps(
                {
                    "request_line": request_line,
                    "headers": headers,
                    "body_b64": base64.b64encode(body).decode("ascii"),
                }
            ).encode()
            sock.sendall(
                b"HTTP/1.1 200 OK\r\n"
                b"Content-Type: application/json\r\n"
                b"Connection: close\r\n"
                b"Content-Length: " + str(len(response)).encode() + b"\r\n\r\n"
                + response
            )


class OriginServer(ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self, mode: str = "echo"):
        super().__init__(("127.0.0.1", 0), OriginHandler)
        self.mode = mode
        self.lock = threading.Lock()
        self.requests: list[tuple[str, list[tuple[str, str]], bytes]] = []

    @property
    def port(self) -> int:
        return self.server_address[1]


@contextmanager
def origin(mode: str = "echo"):
    server = OriginServer(mode=mode)
    thread = start_server(server)
    try:
        yield server
    finally:
        stop_server(server, thread)


@contextmanager
def raw_echo_origin():
    with origin(mode="raw_echo") as server:
        yield server


# -- mock origin (WebSocket) --------------------------------------------------


def read_ws_frame(sock: socket.socket) -> tuple[bool, int, bytes]:
    first, second = recv_exact(sock, 2)
    fin = bool(first & 0x80)
    opcode = first & 0x0F
    masked = bool(second & 0x80)
    length = second & 0x7F
    if length == 126:
        length = struct.unpack("!H", recv_exact(sock, 2))[0]
    elif length == 127:
        length = struct.unpack("!Q", recv_exact(sock, 8))[0]
    mask = recv_exact(sock, 4) if masked else b""
    payload = recv_exact(sock, length) if length else b""
    if masked:
        payload = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
    return fin, opcode, payload


class WSOriginHandler(BaseRequestHandler):
    def handle(self) -> None:
        server = self.server
        sock = self.request
        head, _ = read_http_head(sock)
        request_line, headers = parse_head(head)
        key = header(headers, "sec-websocket-key")
        requested = header(headers, "sec-websocket-protocol")
        with server.lock:
            server.handshakes.append({"request_line": request_line, "headers": headers})
        if not key:
            sock.sendall(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            return
        response = (
            "HTTP/1.1 101 Switching Protocols\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Accept: {accept_key(key)}\r\n"
        )
        if requested:
            # Origin picks the first offered subprotocol; the proxy must pass
            # the negotiation through untouched.
            selected = requested.split(",")[0].strip()
            response += f"Sec-WebSocket-Protocol: {selected}\r\n"
            server.selected_subprotocol = selected
        response += "\r\n"
        sock.sendall(response.encode("iso-8859-1"))
        while True:
            try:
                fin, opcode, payload = read_ws_frame(sock)
            except (ConnectionError, OSError):
                return
            if opcode == OP_CLOSE:
                sock.sendall(encode_frame(OP_CLOSE, payload))
                return
            if opcode == OP_PING:
                sock.sendall(encode_frame(OP_PONG, payload))
            elif opcode in (OP_TEXT, OP_BINARY):
                sock.sendall(encode_frame(opcode, payload))


class WSOriginServer(ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), WSOriginHandler)
        self.lock = threading.Lock()
        self.handshakes: list[dict] = []
        self.selected_subprotocol = ""

    @property
    def port(self) -> int:
        return self.server_address[1]


@contextmanager
def ws_origin():
    server = WSOriginServer()
    thread = start_server(server)
    try:
        yield server
    finally:
        stop_server(server, thread)


# -- dummy Clash HTTP proxy ---------------------------------------------------


class ClashHandler(BaseRequestHandler):
    def handle(self) -> None:
        server = self.server
        sock = self.request
        head, rest = read_http_head(sock)
        line, _headers = parse_head(head)
        method, target = (line.split(" ") + ["", ""])[:2]
        if method != "CONNECT":
            with server.lock:
                server.non_connect.append(line)
            sock.sendall(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
            return
        with server.lock:
            server.targets.append(target)
        host, _, port_text = target.rpartition(":")
        try:
            remote = socket.create_connection((host, int(port_text)), timeout=5)
        except OSError:
            sock.sendall(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
            return
        sock.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        if rest:
            remote.sendall(rest)
        relay_bidirectional(sock, remote)


class DummyClash(ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), ClashHandler)
        self.lock = threading.Lock()
        self.targets: list[str] = []
        self.non_connect: list[str] = []

    @property
    def port(self) -> int:
        return self.server_address[1]


@contextmanager
def dummy_clash():
    server = DummyClash()
    thread = start_server(server)
    try:
        yield server
    finally:
        stop_server(server, thread)


# -- dummy SOCKS5 upstream ----------------------------------------------------


class Socks5Handler(BaseRequestHandler):
    def handle(self) -> None:
        server = self.server
        sock = self.request
        _, nmethods = recv_exact(sock, 2)
        methods = recv_exact(sock, nmethods)
        if server.require_auth:
            if 0x02 not in methods:
                sock.sendall(b"\x05\xff")
                return
            sock.sendall(b"\x05\x02")
            # RFC 1929 subnegotiation: VER | ULEN | UNAME | PLEN | PASSWD.
            recv_exact(sock, 1)  # subnegotiation VER
            user = recv_exact(sock, recv_exact(sock, 1)[0])
            password = recv_exact(sock, recv_exact(sock, 1)[0])
            with server.lock:
                server.auth_attempts.append((user, password))
            if user != server.user or password != server.password:
                sock.sendall(b"\x01\x01")
                return
            sock.sendall(b"\x01\x00")
        else:
            sock.sendall(b"\x05\x00")
        _, _, _, atyp = recv_exact(sock, 4)
        if atyp == 0x01:
            addr = socket.inet_ntoa(recv_exact(sock, 4))
        elif atyp == 0x03:
            addr = recv_exact(sock, recv_exact(sock, 1)[0]).decode()
        elif atyp == 0x04:
            addr = socket.inet_ntop(socket.AF_INET6, recv_exact(sock, 16))
        else:
            sock.sendall(b"\x05\x08\x00\x01" + b"\x00" * 6)
            return
        (port,) = struct.unpack("!H", recv_exact(sock, 2))
        with server.lock:
            server.targets.append(f"{addr}:{port}")
        try:
            remote = socket.create_connection((addr, port), timeout=5)
        except OSError:
            sock.sendall(b"\x05\x01\x00\x01" + b"\x00" * 6)
            return
        sock.sendall(b"\x05\x00\x00\x01" + b"\x00" * 6)
        relay_bidirectional(sock, remote)


class DummySocks5(ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self, require_auth: bool = False):
        super().__init__(("127.0.0.1", 0), Socks5Handler)
        self.require_auth = require_auth
        self.user = b"clash-user"
        self.password = b"clash-pass"
        self.lock = threading.Lock()
        self.targets: list[str] = []
        self.auth_attempts: list[tuple[bytes, bytes]] = []

    @property
    def port(self) -> int:
        return self.server_address[1]


@contextmanager
def dummy_socks5(require_auth: bool = False):
    server = DummySocks5(require_auth=require_auth)
    thread = start_server(server)
    try:
        yield server
    finally:
        stop_server(server, thread)


# -- fake internal MITM -------------------------------------------------------


class FakeMitmHandler(BaseRequestHandler):
    def handle(self) -> None:
        server = self.server
        sock = self.request
        head, rest = read_http_head(sock)
        request_line, headers = parse_head(head)
        with server.lock:
            server.heads.append({"request_line": request_line, "headers": headers})
        if request_line.startswith("CONNECT"):
            sock.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            if rest:
                sock.sendall(rest)
            while True:
                try:
                    data = sock.recv(65536)
                except OSError:
                    return
                if not data:
                    return
                sock.sendall(data)
        else:
            # Plain HTTP forwarded in absolute-form by the frontend.
            body = json.dumps({"seen_target": request_line}).encode()
            sock.sendall(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                b"Connection: close\r\nContent-Length: "
                + str(len(body)).encode()
                + b"\r\n\r\n" + body
            )


class FakeMitm(ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), FakeMitmHandler)
        self.lock = threading.Lock()
        self.heads: list[dict] = []

    @property
    def port(self) -> int:
        return self.server_address[1]

    def connect_heads(self) -> list[dict]:
        return [head for head in self.heads if head["request_line"].startswith("CONNECT")]


@contextmanager
def fake_mitm():
    server = FakeMitm()
    thread = start_server(server)
    try:
        yield server
    finally:
        stop_server(server, thread)


# -- frontend harness ---------------------------------------------------------


def build_runtime(tmp_path: Path, config: FrontendConfig) -> FrontendRuntime:
    return FrontendRuntime(config)


def make_config(tmp_path: Path, **overrides) -> FrontendConfig:
    """A fully isolated FrontendConfig (token/registry/policy/log under tmp)."""
    base = tmp_path / "rt"
    base.mkdir(parents=True, exist_ok=True)
    defaults = dict(
        listen_port=0,
        mitm_port=free_port(),
        upstream="",
        token_file=str(base / "internal-token"),
        registry_file=str(base / "endpoints.json"),
        policy_file=str(base / "policy.json"),
        log_file=str(base / "frontend.jsonl"),
        discovery_file=str(base / "discovery.jsonl"),
        launch_registry_file=str(base / "launch-sessions.json"),
    )
    (base / "internal-token").write_text(TEST_TOKEN, encoding="utf-8")
    data = json.loads(json.dumps(DEFAULT_DATA))
    data["endpoints"].extend(overrides.pop("extra_endpoints", ()))
    (base / "endpoints.json").write_text(json.dumps(data), encoding="utf-8")
    (base / "policy.json").write_text(json.dumps(overrides.pop("policy", None) or {}), encoding="utf-8")
    (base / "launch-sessions.json").write_text(
        json.dumps(overrides.pop("launch_sessions", None) or []), encoding="utf-8"
    )
    defaults.update(overrides)
    return FrontendConfig(**defaults)


class FrontendHarness:
    def __init__(self, tmp_path: Path, **overrides):
        token = overrides.pop("token", TEST_TOKEN)
        attributor = overrides.pop("attributor", None)
        config = make_config(tmp_path, **overrides)
        if token != TEST_TOKEN:
            Path(config.token_file).write_text(token, encoding="utf-8")
            self.runtime = FrontendRuntime(config)
        else:
            self.runtime = FrontendRuntime(config)
        if attributor is not None:
            self.runtime.attributor = attributor
        self.server = make_server(self.runtime)
        # The loop guard must know the real bound port (chosen by bind(0)).
        self.runtime.config.listen_port = self.server.server_address[1]
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(5)

    @property
    def log_path(self) -> Path:
        return Path(self.runtime.config.log_file)

    def records(self) -> list[dict]:
        path = self.log_path
        if not path.exists():
            return []
        return [
            json.loads(line)
            for line in path.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]

    def wait_for_close(self, timeout: float = 3.0) -> dict | None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            for record in self.records():
                if record.get("event") == "connection.closed":
                    return record
            time.sleep(0.05)
        return None


@contextmanager
def harness(tmp_path: Path, **kwargs):
    server = FrontendHarness(tmp_path, **kwargs)
    try:
        yield server
    finally:
        server.stop()


# -- client helpers -----------------------------------------------------------


def send_via_frontend(fe_port: int, raw: bytes) -> socket.socket:
    sock = socket.create_connection(("127.0.0.1", fe_port), timeout=15)
    sock.settimeout(15)
    sock.sendall(raw)
    return sock


def connect_request(fe_port: int, authority: str) -> tuple[socket.socket, bytes]:
    """Send CONNECT through the frontend; return (socket, response head)."""
    sock = send_via_frontend(
        fe_port, f"CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n".encode()
    )
    head, _rest = read_http_head(sock)
    return sock, head


def http_get_via_frontend(
    fe_port: int, origin_port: int, path: str, extra: str = "", method: str = "GET"
) -> tuple[bytes, bytes]:
    sock = send_via_frontend(
        fe_port,
        (
            f"{method} http://127.0.0.1:{origin_port}{path} HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{origin_port}\r\n{extra}\r\n"
        ).encode(),
    )
    head, rest = read_http_head(sock)
    headers = parse_head(head)[1]
    length = int(header(headers, "content-length") or 0)
    body = rest
    while len(body) < length:
        chunk = sock.recv(65536)
        if not chunk:
            break
        body += chunk
    sock.close()
    return head, body


# -- configuration-level tests ------------------------------------------------


def test_authority_validation_rejects_garbage():
    for bad in ("", ":443", "fo o.test:443", "host:0", "host:70000", "host:-1", "host:abc"):
        try:
            _host_port(bad)
        except ValueError:
            continue
        raise AssertionError(f"authority {bad!r} should have been rejected")
    assert _host_port("api.openai.com:443") == ("api.openai.com", 443)
    assert _host_port("[::1]:8080") == ("::1", 8080)
    assert _host_port("example.test") == ("example.test", 443)
    assert _is_loopback_host("localhost")
    assert _is_loopback_host("127.0.0.1")
    assert _is_loopback_host("LOCALHOST.")
    assert not _is_loopback_host("example.test")


def test_reserved_ports_parsing():
    assert _parse_reserved_ports("8787, 18082,,18083") == (8787, 18082, 18083)
    assert _parse_reserved_ports("") == ()
    try:
        _parse_reserved_ports("70000")
    except ValueError:
        pass
    else:
        raise AssertionError("out-of-range reserved port must be rejected")


def test_upstream_must_be_explicit(tmp_path):
    for rejected in ("auto", "system", "ftp://proxy.test:21", "socks4://127.0.0.1:1080"):
        try:
            build_runtime(tmp_path, make_config(tmp_path, upstream=rejected))
        except ValueError:
            continue
        raise AssertionError(f"upstream {rejected!r} must be rejected (no implicit system proxy)")
    # Explicit forms are accepted; "auto" is resolved by the orchestrator, and
    # "" / direct:// mean explicit direct egress.
    for accepted in ("", "direct://", "http://127.0.0.1:7890", "socks5://127.0.0.1:7890"):
        build_runtime(tmp_path, make_config(tmp_path, upstream=accepted))


def test_proxy_loop_configuration_rejected(tmp_path):
    listen, mitm, reserved = free_port(), free_port(), free_port()
    try:
        build_runtime(tmp_path, make_config(tmp_path, listen_port=listen, mitm_port=listen))
    except ValueError:
        pass
    else:
        raise AssertionError("listen == mitm must be rejected")
    try:
        build_runtime(
            tmp_path,
            make_config(
                tmp_path,
                listen_port=listen,
                mitm_port=mitm,
                upstream=f"http://127.0.0.1:{reserved}",
                reserved_ports=(reserved,),
            ),
        )
    except ValueError:
        pass
    else:
        raise AssertionError("upstream colliding with a reserved service port must be rejected")


def test_forbidden_local_targets(tmp_path):
    gateway = free_port()
    with harness(tmp_path, reserved_ports=(gateway,)) as fe:
        assert fe.runtime.is_forbidden_local_target("127.0.0.1", fe.port)
        assert fe.runtime.is_forbidden_local_target("localhost", fe.runtime.config.mitm_port)
        assert fe.runtime.is_forbidden_local_target("127.0.0.1", gateway)
        assert not fe.runtime.is_forbidden_local_target("example.test", fe.port)
        assert not fe.runtime.is_forbidden_local_target("127.0.0.1", free_port())


# -- end-to-end: plain HTTP ---------------------------------------------------


def test_plain_http_absolute_form_normalized(tmp_path):
    with origin() as echo, harness(tmp_path) as fe:
        head, body = http_get_via_frontend(
            fe.port,
            echo.port,
            "/some/path?x=1&y=2",
            extra="X-Custom-Header: keep-me\r\nProxy-Connection: keep-alive\r\n",
        )
        assert b" 200 " in head
        payload = json.loads(body)
        assert payload["request_line"] == "GET /some/path?x=1&y=2 HTTP/1.1"
        names = {name.lower() for name, _ in payload["headers"]}
        assert "x-custom-header" in names
        assert header(payload["headers"], "X-Custom-Header") == "keep-me"
        # proxy hop headers must not leak to the origin
        assert "proxy-connection" not in names


def test_plain_http_synthesizes_missing_host(tmp_path):
    with origin() as echo, harness(tmp_path) as fe:
        sock = send_via_frontend(
            fe.port, f"GET http://127.0.0.1:{echo.port}/nohost HTTP/1.1\r\n\r\n".encode()
        )
        head, rest = read_http_head(sock)
        assert b" 200 " in head
        payload = json.loads(rest)
        assert header(payload["headers"], "Host") == f"127.0.0.1:{echo.port}"
        sock.close()


def test_plain_http_origin_form_is_rejected(tmp_path):
    with origin() as echo, harness(tmp_path) as fe:
        sock = send_via_frontend(
            fe.port,
            f"GET /direct HTTP/1.1\r\nHost: 127.0.0.1:{echo.port}\r\n\r\n".encode(),
        )
        head, _ = read_http_head(sock)
        assert b" 400 " in head
        sock.close()


def test_plain_http_large_body_forwarded_intact(tmp_path):
    with origin() as echo, harness(tmp_path) as fe:
        blob = bytes(range(256)) * 2048  # 512 KiB
        sock = send_via_frontend(
            fe.port,
            (
                f"POST http://127.0.0.1:{echo.port}/upload HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{echo.port}\r\n"
                f"Content-Length: {len(blob)}\r\n\r\n"
            ).encode() + blob,
        )
        head, rest = read_http_head(sock)
        assert b" 200 " in head
        body = read_full_response(sock, head, rest)
        returned = json.loads(body)
        assert base64.b64decode(returned["body_b64"]) == blob
        sock.close()


def test_plain_http_slow_body_forwarded(tmp_path):
    with origin() as echo, harness(tmp_path) as fe:
        blob = b"slow-body-" * 4000  # 40 KiB
        sock = send_via_frontend(
            fe.port,
            (
                f"POST http://127.0.0.1:{echo.port}/slow HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{echo.port}\r\n"
                f"Content-Length: {len(blob)}\r\n\r\n"
            ).encode(),
        )
        # Dribble the body; the frontend must not rush, buffer or truncate it.
        for index in range(0, len(blob), 4096):
            sock.sendall(blob[index : index + 4096])
            time.sleep(0.05)
        head, rest = read_http_head(sock)
        assert b" 200 " in head
        body = read_full_response(sock, head, rest)
        returned = json.loads(body)
        assert base64.b64decode(returned["body_b64"]) == blob
        sock.close()


def test_plain_http_loop_target_rejected(tmp_path):
    with harness(tmp_path) as fe:
        sock = send_via_frontend(
            fe.port,
            f"GET http://127.0.0.1:{fe.port}/loop HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".encode(),
        )
        head, _ = read_http_head(sock)
        assert b" 403 " in head
        sock.close()


# -- end-to-end: CONNECT ------------------------------------------------------


def test_connect_unknown_host_raw_tunnel(tmp_path):
    with raw_echo_origin() as echo, harness(tmp_path, extra_endpoints=(
        {
            "id": "test-llm",
            "provider": "test",
            "hosts": ["llm.test.local"],
            "ports": [443],
            "protocols": ["https"],
            "adapter": "openai_chat",
            "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
        },
    )) as fe:
        sock, head = connect_request(fe.port, f"127.0.0.1:{echo.port}")
        assert b" 200 " in head
        # Opaque bytes flow untouched in both directions (TLS would live here).
        sock.sendall(b"OPAQUE-CLIENT-BYTES")
        assert recv_exact(sock, len(b"OPAQUE-CLIENT-BYTES")) == b"OPAQUE-CLIENT-BYTES"
        sock.close()
        time.sleep(0.2)
        decisions = [r for r in fe.records() if r.get("event") == "decision"]
        assert decisions and decisions[-1]["phase"] == "pre_tls"
        assert decisions[-1]["decision"] == "passthrough"
        assert decisions[-1]["reason"] == "unknown_endpoint"


def test_connect_known_llm_host_enters_mitm_with_token(tmp_path):
    llm_endpoint = {
        "id": "test-llm",
        "provider": "test",
        "hosts": ["llm.test.local"],
        "ports": [443],
        "protocols": ["https"],
        "adapter": "openai_chat",
        "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
    }
    with fake_mitm() as mitm, harness(
        tmp_path, mitm_port=mitm.port, extra_endpoints=(llm_endpoint,)
    ) as fe:
        sock, head = connect_request(fe.port, "llm.test.local:443")
        assert b" 200 " in head
        sock.sendall(b"HELLO-MITM")
        assert recv_exact(sock, len(b"HELLO-MITM")) == b"HELLO-MITM"
        sock.close()
        time.sleep(0.2)
        heads = mitm.connect_heads()
        assert heads, "frontend must forward known LLM CONNECT to the internal MITM"
        line, headers = heads[-1]["request_line"], heads[-1]["headers"]
        assert line == "CONNECT llm.test.local:443 HTTP/1.1"
        assert header(headers, "X-Agent-Router-Token") == TEST_TOKEN
        payload = decode_app_header(header(headers, "X-Agent-Router-App"))
        assert payload["endpoint_id"] == "test-llm"
        assert header(headers, "X-Agent-Router-Connection-Id").startswith("conn-")
        assert int(header(headers, "X-Agent-Router-Client-Port")) > 0
        decisions = [r for r in fe.records() if r.get("event") == "decision"]
        assert decisions[-1]["decision"] == "gateway"
        assert decisions[-1]["endpoint_id"] == "test-llm"


def test_global_bypass_host_tunnels_raw_even_if_endpoint_known(tmp_path):
    llm_endpoint = {
        "id": "test-llm",
        "provider": "test",
        "hosts": ["127.0.0.1"],
        "ports": [443],
        "protocols": ["https"],
        "adapter": "openai_chat",
        "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
    }
    with fake_mitm() as mitm, raw_echo_origin() as tls_stand_in, harness(
        tmp_path,
        mitm_port=mitm.port,
        policy={"global_bypass_hosts": ["127.0.0.1"]},
        extra_endpoints=(llm_endpoint,),
    ) as fe:
        # 127.0.0.1 is a registered (known) endpoint host, but the global
        # pre-TLS bypass gate wins: raw tunnel, MITM never contacted.
        sock, head = connect_request(fe.port, f"127.0.0.1:{tls_stand_in.port}")
        assert b" 200 " in head
        sock.sendall(b"RAW-GATE")
        assert recv_exact(sock, len(b"RAW-GATE")) == b"RAW-GATE"
        sock.close()
        time.sleep(0.2)
        assert not mitm.connect_heads()
        decisions = [r for r in fe.records() if r.get("event") == "decision"]
        assert decisions[-1]["decision"] == "passthrough"
        assert decisions[-1]["reason"] == "global_bypass"


def test_mitm_down_known_host_fails_closed_unknown_host_flows(tmp_path):
    dead_mitm = free_port()  # nothing listens here
    with raw_echo_origin() as echo, harness(tmp_path, mitm_port=dead_mitm) as fe:
        # Ordinary traffic passes while the MITM chain is down.
        sock, head = connect_request(fe.port, f"127.0.0.1:{echo.port}")
        assert b" 200 " in head
        sock.sendall(b"STILL-FLOWS")
        assert recv_exact(sock, len(b"STILL-FLOWS")) == b"STILL-FLOWS"
        sock.close()
        # A known LLM endpoint fails closed with a clear 502, never silently
        # falling back to direct egress.
        sock2, head2 = connect_request(fe.port, "api.openai.com:443")
        assert b" 502 " in head2
        sock2.close()


def test_connect_to_dead_target_returns_502(tmp_path):
    dead = free_port()
    with harness(tmp_path) as fe:
        sock, head = connect_request(fe.port, f"127.0.0.1:{dead}")
        assert b" 502 " in head
        sock.close()


def test_connect_bad_authorities_rejected(tmp_path):
    with harness(tmp_path) as fe:
        for authority in (
            "127.0.0.1:0",
            "127.0.0.1:70000",
            "127.0.0.1:abc",
            "[bad:443",
            ":443",
        ):
            sock = send_via_frontend(
                fe.port,
                f"CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n".encode(),
            )
            head, _ = read_http_head(sock)
            assert b" 400 " in head, authority
            sock.close()


def test_connect_loop_targets_rejected(tmp_path):
    gateway = free_port()
    with harness(tmp_path, reserved_ports=(gateway,)) as fe:
        for target in (
            f"127.0.0.1:{fe.port}",
            f"localhost:{fe.runtime.config.mitm_port}",
            f"127.0.0.1:{gateway}",
        ):
            sock, head = connect_request(fe.port, target)
            assert b" 403 " in head, target
            sock.close()
        time.sleep(0.2)
        blocked = [r for r in fe.records() if r.get("event") == "proxy_loop_blocked"]
        assert len(blocked) == 3


# -- end-to-end: upstream proxies ---------------------------------------------


def test_dummy_clash_upstream_used_for_raw_tunnel(tmp_path):
    with raw_echo_origin() as echo, dummy_clash() as clash, harness(
        tmp_path, upstream=f"http://127.0.0.1:{clash.port}"
    ) as fe:
        sock, head = connect_request(fe.port, f"127.0.0.1:{echo.port}")
        assert b" 200 " in head
        sock.sendall(b"VIA-CLASH")
        assert recv_exact(sock, len(b"VIA-CLASH")) == b"VIA-CLASH"
        sock.close()
        time.sleep(0.2)
        assert clash.targets == [f"127.0.0.1:{echo.port}"]
        # The upstream only ever sees the origin target, never QioQio itself.
        assert all(not target.endswith(f":{fe.port}") for target in clash.targets)


def test_dummy_clash_upstream_used_for_plain_http(tmp_path):
    with origin() as echo, dummy_clash() as clash, harness(
        tmp_path, upstream=f"http://127.0.0.1:{clash.port}"
    ) as fe:
        head, body = http_get_via_frontend(fe.port, echo.port, "/through/clash")
        assert b" 200 " in head
        payload = json.loads(body)
        assert payload["request_line"] == "GET /through/clash HTTP/1.1"
        assert clash.targets, "plain HTTP egress must traverse the explicit upstream"
        assert all(not target.endswith(f":{fe.port}") for target in clash.targets)


def test_socks5_upstream_used_for_raw_tunnel(tmp_path):
    with raw_echo_origin() as echo, dummy_socks5() as socks, harness(
        tmp_path, upstream=f"socks5://127.0.0.1:{socks.port}"
    ) as fe:
        sock, head = connect_request(fe.port, f"127.0.0.1:{echo.port}")
        assert b" 200 " in head
        sock.sendall(b"VIA-SOCKS5")
        assert recv_exact(sock, len(b"VIA-SOCKS5")) == b"VIA-SOCKS5"
        sock.close()
        time.sleep(0.2)
        assert socks.targets == [f"127.0.0.1:{echo.port}"]


def test_socks5_upstream_with_credentials(tmp_path):
    with raw_echo_origin() as echo, dummy_socks5(require_auth=True) as socks, harness(
        tmp_path,
        upstream=f"socks5://clash-user:clash-pass@127.0.0.1:{socks.port}",
    ) as fe:
        sock, head = connect_request(fe.port, f"127.0.0.1:{echo.port}")
        assert b" 200 " in head
        sock.sendall(b"AUTH-SOCKS5")
        assert recv_exact(sock, len(b"AUTH-SOCKS5")) == b"AUTH-SOCKS5"
        sock.close()
        time.sleep(0.2)
        assert socks.auth_attempts == [(b"clash-user", b"clash-pass")]
        assert socks.targets == [f"127.0.0.1:{echo.port}"]


def test_upstream_refused_connect_returns_502(tmp_path):
    with dummy_clash() as clash, harness(
        tmp_path, upstream=f"http://127.0.0.1:{clash.port}"
    ) as fe:
        dead = free_port()
        sock, head = connect_request(fe.port, f"127.0.0.1:{dead}")
        # The dummy clash refuses (502); the frontend surfaces an explicit
        # 502 instead of silently falling back to direct egress.
        assert b" 502 " in head
        sock.close()


# -- end-to-end: streaming ----------------------------------------------------


def test_sse_chunks_forwarded_unbuffered(tmp_path):
    with origin(mode="sse") as sse, harness(tmp_path) as fe:
        sock = send_via_frontend(
            fe.port,
            (
                f"GET http://127.0.0.1:{sse.port}/stream HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{sse.port}\r\n"
                "Accept: text/event-stream\r\n\r\n"
            ).encode(),
        )
        head, rest = read_http_head(sock)
        assert b" 200 " in head
        assert b"chunked" in head
        # read_http_head may already carry the first data bytes: scan them too.
        buf = rest
        t_first = None
        if b"data: chunk-0" in buf:
            t_first = time.time()
        t_end = None
        deadline = time.time() + 10
        while time.time() < deadline:
            try:
                chunk = sock.recv(4096)
            except socket.timeout:
                break
            if not chunk:
                break
            now = time.time()
            if b"data: chunk-0" in chunk and t_first is None:
                t_first = now
            buf += chunk
            if b"data: chunk-3" in buf and t_end is None:
                t_end = now
                break
        sock.close()
        assert t_first is not None, "first SSE chunk never arrived"
        assert t_end is not None, "final SSE chunk never arrived"
        # The first chunk arrived well before the stream finished: the
        # frontend does not buffer the whole response.
        assert t_end - t_first >= 0.2, (t_end - t_first, buf)


# -- end-to-end: WebSocket ----------------------------------------------------


def test_websocket_over_connect_tunnel_bidirectional(tmp_path):
    with ws_origin() as wsserver, harness(tmp_path) as fe:
        sock, head = connect_request(fe.port, f"127.0.0.1:{wsserver.port}")
        assert b" 200 " in head
        key = "dGhlIHNhbXBsZSBub25jZQ=="
        sock.sendall(
            (
                "GET /ws HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{wsserver.port}\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                f"Sec-WebSocket-Key: {key}\r\n"
                "Sec-WebSocket-Version: 13\r\n"
                "Sec-WebSocket-Protocol: chat.v1, binary.v2\r\n"
                "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\r\n"
            ).encode()
        )
        resp_head, _ = read_http_head(sock)
        text = resp_head.decode("iso-8859-1")
        assert " 101 " in text
        assert "chat.v1" in text, "subprotocol negotiation must pass through untouched"
        # The extension offer is simply declined by the origin, not stripped
        # or rewritten by the proxy.
        assert "permessage-deflate" not in text
        # Bidirectional data frames.
        sock.sendall(encode_frame(OP_TEXT, b"frame-one", mask=True))
        _, opcode, payload = read_ws_frame(sock)
        assert opcode == OP_TEXT and payload == b"frame-one"
        sock.sendall(encode_frame(OP_BINARY, b"\x00\x01\x02", mask=True))
        _, opcode, payload = read_ws_frame(sock)
        assert opcode == OP_BINARY and payload == b"\x00\x01\x02"
        # Ping/Pong.
        sock.sendall(encode_frame(OP_PING, b"keep-alive", mask=True))
        _, opcode, payload = read_ws_frame(sock)
        assert opcode == OP_PONG and payload == b"keep-alive"
        # Close handshake.
        sock.sendall(encode_frame(OP_CLOSE, struct.pack("!H", 1000) + b"bye", mask=True))
        _, opcode, payload = read_ws_frame(sock)
        assert opcode == OP_CLOSE and int.from_bytes(payload[:2], "big") == 1000
        sock.close()


def test_websocket_plain_http_upgrade_passthrough(tmp_path):
    # Native WebSocket upgrade without CONNECT (plain http:// host): must be
    # forwarded as-is and logged with websocket=true.
    with ws_origin() as wsserver, harness(tmp_path) as fe:
        sock = send_via_frontend(
            fe.port,
            (
                f"GET http://127.0.0.1:{wsserver.port}/v1/responses HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{wsserver.port}\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                "Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode(),
        )
        resp_head, _ = read_http_head(sock)
        assert b" 101 " in resp_head
        sock.sendall(encode_frame(OP_TEXT, b"over-plain-http", mask=True))
        _, opcode, payload = read_ws_frame(sock)
        assert opcode == OP_TEXT and payload == b"over-plain-http"
        sock.close()
        time.sleep(0.2)
        decisions = [r for r in fe.records() if r.get("event") == "decision"]
        assert decisions and decisions[-1].get("websocket") is True


# -- end-to-end: cancellation and relay lifecycle -----------------------------


def test_client_cancel_releases_connection_and_frontend_serves_on(tmp_path):
    with origin(mode="dribble") as dribbler, harness(tmp_path) as fe:
        sock = send_via_frontend(
            fe.port,
            (
                f"GET http://127.0.0.1:{dribbler.port}/big HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{dribbler.port}\r\n\r\n"
            ).encode(),
        )
        head, _ = read_http_head(sock)
        assert b" 200 " in head
        sock.recv(1024)  # some body bytes
        sock.close()  # client cancels mid-response
        closed = fe.wait_for_close()
        assert closed is not None, "cancelled connection must be logged as closed"
        assert closed.get("bytes_to_client", 0) > 0
        # The frontend is still healthy after the cancellation.
        with origin() as echo2:
            head, body = http_get_via_frontend(fe.port, echo2.port, "/after/cancel")
            assert b" 200 " in head


# -- end-to-end: TLS ----------------------------------------------------------


def _self_signed_cert(tmp_path: Path) -> tuple[Path, Path]:
    cert = tmp_path / "cert.pem"
    key = tmp_path / "key.pem"
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048",
            "-keyout", str(key), "-out", str(cert),
            "-days", "1", "-nodes", "-subj", "/CN=tunnel-tls.test",
        ],
        check=True,
        capture_output=True,
    )
    return cert, key


class TLSOriginHandler(BaseRequestHandler):
    def handle(self) -> None:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(self.server.cert, self.server.key)
        try:
            conn = ctx.wrap_socket(self.request, server_side=True)
        except (ssl.SSLError, OSError):
            return
        try:
            data = conn.recv(1024)
            conn.sendall(b"TLS-ORIGIN-ECHO:" + data)
        except OSError:
            pass
        finally:
            conn.close()


class TLSOriginServer(ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def __init__(self, cert: Path, key: Path):
        super().__init__(("127.0.0.1", 0), TLSOriginHandler)
        self.cert = str(cert)
        self.key = str(key)

    @property
    def port(self) -> int:
        return self.server_address[1]


def test_tls_verification_preserved_over_raw_tunnel(tmp_path):
    cert, key = _self_signed_cert(tmp_path)
    server = TLSOriginServer(cert, key)
    thread = start_server(server)
    try:
        with harness(tmp_path) as fe:
            # 1) A verifying client must fail: the frontend must not MITM or
            #    replace the origin certificate.  The tunnel target is
            #    loopback (authorities must resolve); the cert name is only
            #    used by the client for SNI/verification.
            sock, head = connect_request(fe.port, f"127.0.0.1:{server.port}")
            assert b" 200 " in head
            verifying = ssl.create_default_context()
            try:
                verifying.wrap_socket(sock, server_hostname="tunnel-tls.test")
            except ssl.SSLError:
                pass
            else:
                raise AssertionError("self-signed origin cert must fail verification")
            sock.close()
            # 2) A client that opts out succeeds and sees the original cert.
            sock2, head2 = connect_request(fe.port, f"127.0.0.1:{server.port}")
            assert b" 200 " in head2
            insecure = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            insecure.check_hostname = False
            insecure.verify_mode = ssl.CERT_NONE
            tls = insecure.wrap_socket(sock2, server_hostname="tunnel-tls.test")
            der = tls.getpeercert(binary_form=True)
            expected = ssl.PEM_cert_to_DER_cert(cert.read_text())
            assert der == expected, "raw tunnel must deliver the origin certificate verbatim"
            tls.sendall(b"inside-tls")
            assert (
                recv_exact(tls, len(b"TLS-ORIGIN-ECHO:inside-tls"))
                == b"TLS-ORIGIN-ECHO:inside-tls"
            )
            tls.close()
    finally:
        stop_server(server, thread)


# -- end-to-end: MITM forwarding of plain HTTP -------------------------------


def test_known_llm_plain_http_forwarded_to_mitm_in_absolute_form(tmp_path):
    llm_endpoint = {
        "id": "test-llm-plain",
        "provider": "test",
        "hosts": ["http-llm.test.local"],
        "ports": [80],
        "protocols": ["https"],
        "adapter": "openai_chat",
        "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
    }
    with fake_mitm() as mitm, harness(
        tmp_path, mitm_port=mitm.port, extra_endpoints=(llm_endpoint,)
    ) as fe:
        sock = send_via_frontend(
            fe.port,
            (
                "POST http://http-llm.test.local/v1/chat/completions HTTP/1.1\r\n"
                "Host: http-llm.test.local\r\n"
                "X-Custom-Header: preserve-me\r\n"
                "Content-Type: application/json\r\n"
                "Content-Length: 2\r\n\r\n{}"
            ).encode(),
        )
        head, body = read_http_head(sock)
        assert b" 200 " in head
        assert b"seen_target" in body
        sock.close()
        time.sleep(0.2)
        plain_heads = [h for h in mitm.heads if not h["request_line"].startswith("CONNECT")]
        assert plain_heads, "known LLM plain HTTP must be forwarded to the internal MITM"
        line, headers = plain_heads[-1]["request_line"], plain_heads[-1]["headers"]
        # The MITM is a proxy: it receives the absolute-form target and the
        # original method/headers/body untouched.
        assert line == "POST http://http-llm.test.local/v1/chat/completions HTTP/1.1"
        assert header(headers, "X-Custom-Header") == "preserve-me"
        assert header(headers, "X-Agent-Router-Token") == TEST_TOKEN
        payload = decode_app_header(header(headers, "X-Agent-Router-App"))
        assert payload["endpoint_id"] == "test-llm-plain"


# -- attribution ----------------------------------------------------------------


class StubAttributor:
    def __init__(self, info: ProcessInfo | None):
        self.info = info

    def by_local_port(self, port: int) -> ProcessInfo | None:
        return self.info


def llm_https_endpoint() -> dict:
    return {
        "id": "test-llm",
        "provider": "test",
        "hosts": ["llm.test.local"],
        "ports": [443],
        "protocols": ["https"],
        "adapter": "openai_chat",
        "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
    }


def test_socket_attribution_adapter_feeds_identity(tmp_path):
    info = ProcessInfo(
        pid=4242,
        executable="/Applications/Codex.app/Contents/MacOS/codex",
        start_time=123.5,
        name="codex",
        bundle_id="com.example.codex",
    )
    with fake_mitm() as mitm, harness(
        tmp_path,
        mitm_port=mitm.port,
        extra_endpoints=(llm_https_endpoint(),),
        attributor=StubAttributor(info),
    ) as fe:
        sock, head = connect_request(fe.port, "llm.test.local:443")
        assert b" 200 " in head
        sock.close()
        time.sleep(0.2)
        heads = mitm.connect_heads()
        payload = decode_app_header(header(heads[-1]["headers"], "X-Agent-Router-App"))
        assert payload["name"] == "codex"
        assert payload["source"] == "socket_attribution"
        assert payload["confidence"] == "best_effort"
        assert payload["pid"] == 4242


def test_socket_attribution_unknown_stays_unknown(tmp_path):
    with fake_mitm() as mitm, harness(
        tmp_path,
        mitm_port=mitm.port,
        extra_endpoints=(llm_https_endpoint(),),
        attributor=StubAttributor(None),
    ) as fe:
        sock, head = connect_request(fe.port, "llm.test.local:443")
        assert b" 200 " in head
        sock.close()
        time.sleep(0.2)
        heads = mitm.connect_heads()
        payload = decode_app_header(header(heads[-1]["headers"], "X-Agent-Router-App"))
        assert payload["source"] == "unknown"
        assert payload["confidence"] == "unknown"
        decisions = [r for r in fe.records() if r.get("event") == "decision"]
        assert decisions[-1]["source"] == "unknown"
        assert decisions[-1]["confidence"] == "unknown"


def test_launch_session_attribution_authoritative(tmp_path):
    session = {
        "launchSessionId": "launch-test-1",
        "name": "codex",
        "executablePath": "/opt/agents/codex",
        "bundleId": "com.example.codex",
        "signingIdentifier": "com.example.codex",
        "rootPid": 999,
        "processStartTime": 77.0,
        "status": "running",
    }
    with fake_mitm() as mitm, harness(
        tmp_path,
        mitm_port=mitm.port,
        extra_endpoints=(llm_https_endpoint(),),
        launch_sessions=[session],
        launch_session_id="launch-test-1",
    ) as fe:
        sock, head = connect_request(fe.port, "llm.test.local:443")
        assert b" 200 " in head
        sock.close()
        time.sleep(0.2)
        heads = mitm.connect_heads()
        payload = decode_app_header(header(heads[-1]["headers"], "X-Agent-Router-App"))
        assert payload["launch_session_id"] == "launch-test-1"
        assert payload["source"] == "console_launch"
        assert payload["confidence"] == "authoritative"
        decisions = [r for r in fe.records() if r.get("event") == "decision"]
        assert decisions[-1]["source"] == "console_launch"
        assert decisions[-1]["confidence"] == "authoritative"
        assert decisions[-1]["launch_session_id"] == "launch-test-1"


# -- connection metadata --------------------------------------------------------


def test_connection_ids_stable_and_metadata_logged(tmp_path):
    with origin() as echo, harness(tmp_path) as fe:
        for _ in range(2):
            head, _body = http_get_via_frontend(fe.port, echo.port, "/meta")
            assert b" 200 " in head
        time.sleep(0.2)
        records = fe.records()
        opens = [r for r in records if r.get("event") == "connection.open"]
        closed = [r for r in records if r.get("event") == "connection.closed"]
        decisions = [r for r in records if r.get("event") == "decision"]
        assert len(opens) >= 2 and len(closed) >= 2 and len(decisions) >= 2
        ids_open = {r["connection_id"] for r in opens}
        ids_closed = {r["connection_id"] for r in closed}
        ids_decision = {r["connection_id"] for r in decisions}
        assert ids_open == ids_closed == ids_decision
        assert len(ids_open) >= 2, "each connection gets its own stable id"
        for record in closed:
            assert record["bytes_to_upstream"] > 0
            assert record["bytes_to_client"] > 0
            assert record["reason"]
        for record in decisions:
            assert record["request_modified"] is False
