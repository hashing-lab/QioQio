"""Local HTTP proxy frontend for macOS System Proxy takeover.

The frontend is the only component exposed to the system proxy.  It decides,
before TLS termination, whether a CONNECT target is:

  * bypassed / unknown -> raw TCP tunnel (direct or through the explicit
    Clash HTTP proxy);
  * a known LLM endpoint -> CONNECT to the internal mitmproxy with a private
    token and source metadata.

mitmproxy then performs TLS termination and the existing addon decides at the
HTTP/WebSocket layer whether the concrete route is supported.  Unsupported
routes are left untouched and forwarded upstream.

This keeps unknown endpoints out of TLS interception and prevents the router
from becoming a global MITM proxy.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import select
import signal
import socket
import socketserver
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlsplit

from router.config import (
    discovery_log_file,
    internal_token_file,
    launch_registry_file,
    log_path,
    policy_file,
    endpoints_file,
    read_json,
    runtime_dir,
)
from router.discovery import DiscoveryStore
from router.endpoints import EndpointRegistry
from router.policy import AppIdentity, BypassPolicy, Decision
from router.process_info import ProcessAttributor

MAX_HEAD = 64 * 1024
SOCKET_TIMEOUT = 15.0


def _b64_json(payload: dict[str, Any]) -> str:
    raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return base64.urlsafe_b64encode(raw).decode("ascii")


def _read_head(sock: socket.socket) -> tuple[bytes, bytes] | None:
    data = b""
    while b"\r\n\r\n" not in data:
        if len(data) > MAX_HEAD:
            return None
        chunk = sock.recv(4096)
        if not chunk:
            return None
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    return head + b"\r\n\r\n", rest


def _parse_head(head: bytes) -> tuple[str, str, str, list[tuple[str, str]]]:
    text = head.decode("iso-8859-1")
    lines = text.split("\r\n")
    request_line = lines[0] if lines else ""
    parts = request_line.split(" ")
    if len(parts) < 3:
        raise ValueError("malformed request line")
    method, target, version = parts[0].upper(), parts[1], parts[2]
    headers: list[tuple[str, str]] = []
    for line in lines[1:]:
        if not line:
            continue
        name, sep, value = line.partition(":")
        if not sep:
            continue
        headers.append((name.strip(), value.strip()))
    return method, target, version, headers


def _header(headers: list[tuple[str, str]], name: str) -> str:
    wanted = name.lower()
    for key, value in headers:
        if key.lower() == wanted:
            return value
    return ""


def _host_port(target: str, default_port: int = 443) -> tuple[str, int]:
    if target.startswith("["):
        end = target.find("]")
        if end == -1:
            raise ValueError("bad IPv6 authority")
        host = target[1:end]
        rest = target[end + 1 :]
        port = int(rest[1:]) if rest.startswith(":") and rest[1:] else default_port
        return host, port
    if ":" in target:
        host, port_text = target.rsplit(":", 1)
        return host, int(port_text)
    return target, default_port


@dataclass
class FrontendConfig:
    listen_host: str = "127.0.0.1"
    listen_port: int = 18080
    mitm_host: str = "127.0.0.1"
    mitm_port: int = 18081
    upstream: str = ""
    token_file: str = ""
    registry_file: str = ""
    policy_file: str = ""
    log_file: str = ""
    discovery_file: str = ""
    launch_session_id: str = ""
    launch_executable: str = ""
    launch_name: str = ""
    launch_root_pid: int | None = None
    launch_registry_file: str = ""


class FrontendRuntime:
    def __init__(self, config: FrontendConfig):
        self.config = config
        self.registry = EndpointRegistry(config.registry_file or endpoints_file())
        self.policy = BypassPolicy(config.policy_file or policy_file())
        self.discovery = DiscoveryStore(config.discovery_file or discovery_log_file())
        self.attributor = ProcessAttributor()
        self.token = ""
        token_path = Path(config.token_file) if config.token_file else internal_token_file()
        try:
            self.token = token_path.read_text(encoding="utf-8").strip()
        except OSError:
            self.token = ""
        self.log_path = Path(config.log_file) if config.log_file else log_path("frontend.jsonl")
        self._log_lock = threading.Lock()
        self._stop = threading.Event()
        self._upstream_parts = urlsplit(config.upstream) if config.upstream else None
        if self._upstream_parts is not None and self._upstream_parts.scheme not in ("http", ""):
            raise ValueError("upstream must be an http:// proxy URL")
        self._validate_ports()

    def _validate_ports(self) -> None:
        ports = {self.config.listen_port, self.config.mitm_port}
        if self._upstream_parts and self._upstream_parts.port:
            upstream_port = self._upstream_parts.port
            if upstream_port in ports:
                raise ValueError("proxy loop: upstream port equals listen/mitm port")
        if self.config.listen_port == self.config.mitm_port:
            raise ValueError("proxy loop: listen port equals mitm port")

    def log(self, event: str, **fields: Any) -> None:
        record = {"ts": time.time(), "event": event, **fields}
        try:
            with self._log_lock:
                self.log_path.parent.mkdir(parents=True, exist_ok=True)
                with self.log_path.open("a", encoding="utf-8") as handle:
                    handle.write(
                        json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
                    )
                    handle.flush()
        except OSError:
            pass

    def app_identity(self, peer_port: int) -> AppIdentity:
        if self.config.launch_session_id:
            record = None
            path = Path(self.config.launch_registry_file) if self.config.launch_registry_file else launch_registry_file()
            data = read_json(path, [])
            if isinstance(data, list):
                for item in data:
                    if item.get("launchSessionId") == self.config.launch_session_id:
                        record = item
                        break
            if isinstance(record, dict):
                return AppIdentity(
                    name=str(record.get("name") or self.config.launch_name or "agent"),
                    executable=str(record.get("executablePath") or self.config.launch_executable),
                    bundle_id=str(record.get("bundleId") or ""),
                    signing_identifier=str(record.get("signingIdentifier") or ""),
                    pid=int(record.get("rootPid") or 0) or None,
                    process_start_time=record.get("processStartTime"),
                    launch_session_id=self.config.launch_session_id,
                    source="console_launch",
                    confidence="authoritative",
                )
            return AppIdentity(
                name=self.config.launch_name or os.path.basename(self.config.launch_executable),
                executable=self.config.launch_executable,
                launch_session_id=self.config.launch_session_id,
                source="console_launch",
                confidence="authoritative",
                pid=self.config.launch_root_pid,
            )
        info = self.attributor.by_local_port(peer_port)
        if info is None:
            return AppIdentity(source="unknown", confidence="unknown")
        return AppIdentity(
            name=info.name,
            executable=info.executable,
            bundle_id=info.bundle_id,
            signing_identifier=info.signing_identifier,
            pid=info.pid,
            process_start_time=info.start_time,
            source="socket_attribution",
            confidence="best_effort",
        )


class ProxyHandler(socketserver.BaseRequestHandler):
    runtime: FrontendRuntime

    def setup(self) -> None:
        self.request.settimeout(SOCKET_TIMEOUT)

    def handle(self) -> None:
        try:
            peer = self.request.getpeername()
        except OSError:
            return
        if not str(peer[0]).startswith(("127.", "::1")):
            self._send_error(403, "loopback clients only")
            return
        head_result = _read_head(self.request)
        if head_result is None:
            return
        head, rest = head_result
        try:
            method, target, version, headers = _parse_head(head)
        except ValueError:
            self._send_error(400, "malformed request")
            return
        if method == "CONNECT":
            self._handle_connect(target, headers, rest, peer)
        elif method in ("GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"):
            self._handle_http(method, target, version, headers, rest, peer)
        else:
            self._send_error(405, "unsupported method")

    # -- CONNECT ---------------------------------------------------------

    def _handle_connect(
        self,
        target: str,
        headers: list[tuple[str, str]],
        rest: bytes,
        peer: tuple[Any, ...],
    ) -> None:
        try:
            host, port = _host_port(target, 443)
        except ValueError:
            self._send_error(400, "bad CONNECT authority")
            return
        app = self.runtime.app_identity(int(peer[1]))
        endpoint_rule = self.runtime.registry.host_match(host, port)
        decision = self.runtime.policy.pre_tls(app, host, port, endpoint_rule)
        self.runtime.discovery.observe(app, host=host, policy=decision.app_policy)
        self.runtime.log(
            "decision",
            phase="pre_tls",
            decision=decision.action,
            reason=decision.reason,
            host=host,
            port=port,
            app=app.name,
            pid=app.pid,
            launch_session_id=app.launch_session_id,
            source=app.source,
            confidence=app.confidence,
            request_modified=False,
            endpoint_id=decision.endpoint_id,
        )
        if decision.to_gateway:
            ok = self._mitm_tunnel(host, port, app, decision, rest)
        else:
            ok = self._raw_tunnel(host, port, rest)
        if not ok:
            return

    def _send_established(self) -> None:
        self.request.sendall(
            b"HTTP/1.1 200 Connection Established\r\n"
            b"Proxy-Agent: agent-router-frontend\r\n"
            b"\r\n"
        )

    def _mitm_tunnel(
        self,
        host: str,
        port: int,
        app: AppIdentity,
        decision: Decision,
        rest: bytes,
    ) -> bool:
        try:
            upstream = socket.create_connection(
                (self.runtime.config.mitm_host, self.runtime.config.mitm_port),
                timeout=SOCKET_TIMEOUT,
            )
        except OSError as exc:
            self._send_error(502, f"mitm backend unavailable: {exc}")
            return False
        upstream.settimeout(None)
        payload = _b64_json(
            {
                "name": app.name,
                "executable": app.executable,
                "bundle_id": app.bundle_id,
                "signing_identifier": app.signing_identifier,
                "pid": app.pid,
                "process_start_time": app.process_start_time,
                "launch_session_id": app.launch_session_id,
                "source": app.source,
                "confidence": app.confidence,
                "endpoint_id": decision.endpoint_id,
            }
        )
        lines = [
            f"CONNECT {host}:{port} HTTP/1.1",
            f"Host: {host}:{port}",
            "Proxy-Connection: keep-alive",
        ]
        if self.runtime.token:
            lines.append(f"X-Agent-Router-Token: {self.runtime.token}")
        lines.append(f"X-Agent-Router-App: {payload}")
        lines.append(f"X-Agent-Router-Client-Port: {self.client_address[1]}")
        request = ("\r\n".join(lines) + "\r\n\r\n").encode("ascii")
        try:
            upstream.sendall(request)
            response = _read_head(upstream)
            if response is None:
                raise OSError("mitm backend closed")
            status_line = response[0].split(b"\r\n", 1)[0].decode("iso-8859-1")
            if " 200 " not in status_line:
                self._send_error(502, f"mitm backend refused: {status_line}")
                upstream.close()
                return False
            self._send_established()
            if rest:
                upstream.sendall(rest)
            self._pipe(self.request, upstream)
            return True
        except OSError:
            try:
                upstream.close()
            except OSError:
                pass
            return False

    def _raw_tunnel(self, host: str, port: int, rest: bytes) -> bool:
        try:
            upstream = self._open_upstream(host, port)
        except OSError as exc:
            self._send_error(502, f"upstream unavailable: {exc}")
            return False
        try:
            self._send_established()
            if rest:
                upstream.sendall(rest)
            self._pipe(self.request, upstream)
            return True
        except OSError:
            try:
                upstream.close()
            except OSError:
                pass
            return False

    def _open_upstream(self, host: str, port: int) -> socket.socket:
        parts = self.runtime._upstream_parts
        if parts is None or not parts.hostname:
            sock = socket.create_connection((host, port), timeout=SOCKET_TIMEOUT)
            sock.settimeout(None)
            return sock
        sock = socket.create_connection((parts.hostname, parts.port or 80), timeout=SOCKET_TIMEOUT)
        authority = f"{host}:{port}"
        headers = [f"CONNECT {authority} HTTP/1.1", f"Host: {authority}"]
        if parts.username:
            user = unquote(parts.username)
            password = unquote(parts.password or "")
            token = base64.b64encode(f"{user}:{password}".encode()).decode("ascii")
            headers.append(f"Proxy-Authorization: Basic {token}")
        sock.sendall(("\r\n".join(headers) + "\r\n\r\n").encode("ascii"))
        response = _read_head(sock)
        if response is None:
            sock.close()
            raise OSError("upstream proxy closed during CONNECT")
        status = response[0].split(b"\r\n", 1)[0].decode("iso-8859-1")
        if " 200 " not in status:
            sock.close()
            raise OSError(f"upstream proxy refused CONNECT: {status}")
        sock.settimeout(None)
        return sock

    # -- plain HTTP ------------------------------------------------------

    def _handle_http(
        self,
        method: str,
        target: str,
        version: str,
        headers: list[tuple[str, str]],
        rest: bytes,
        peer: tuple[Any, ...],
    ) -> None:
        if not target.startswith("http://"):
            self._send_error(400, "expected absolute-form HTTP proxy request")
            return
        parts = urlsplit(target)
        host, port = parts.hostname, parts.port or 80
        if not host:
            self._send_error(400, "missing host")
            return
        path = parts.path or "/"
        if parts.query:
            path += "?" + parts.query
        app = self.runtime.app_identity(int(peer[1]))
        websocket = _header(headers, "upgrade").lower() == "websocket"
        match = self.runtime.registry.match(host, port, method, path, websocket=websocket)
        decision = self.runtime.policy.request(app, match, host, path, method, websocket)
        self.runtime.discovery.observe(app, host=host, policy=decision.app_policy)
        self.runtime.log(
            "decision",
            phase="request",
            decision=decision.action,
            reason=decision.reason,
            host=host,
            port=port,
            method=method,
            path=path.split("?", 1)[0],
            app=app.name,
            pid=app.pid,
            launch_session_id=app.launch_session_id,
            source=app.source,
            confidence=app.confidence,
            request_modified=decision.request_modified,
            endpoint_id=decision.endpoint_id,
            websocket=websocket,
        )
        if decision.to_gateway:
            self._forward_http_to_mitm(
                method, target, version, headers, rest, host, port, app, decision
            )
        else:
            self._forward_http_raw(method, target, version, headers, rest, host, port)

    def _forward_http_to_mitm(
        self,
        method: str,
        target: str,
        version: str,
        headers: list[tuple[str, str]],
        rest: bytes,
        host: str,
        port: int,
        app: AppIdentity,
        decision: Decision,
    ) -> None:
        try:
            upstream = socket.create_connection(
                (self.runtime.config.mitm_host, self.runtime.config.mitm_port),
                timeout=SOCKET_TIMEOUT,
            )
        except OSError as exc:
            self._send_error(502, f"mitm backend unavailable: {exc}")
            return
        payload = _b64_json(
            {
                "name": app.name,
                "executable": app.executable,
                "bundle_id": app.bundle_id,
                "signing_identifier": app.signing_identifier,
                "pid": app.pid,
                "process_start_time": app.process_start_time,
                "launch_session_id": app.launch_session_id,
                "source": app.source,
                "confidence": app.confidence,
                "endpoint_id": decision.endpoint_id,
            }
        )
        enriched = [(name, value) for name, value in headers if not name.lower().startswith("x-agent-router-")]
        if self.runtime.token:
            enriched.append(("X-Agent-Router-Token", self.runtime.token))
        enriched.append(("X-Agent-Router-App", payload))
        enriched.append(("X-Agent-Router-Client-Port", str(self.client_address[1])))
        head = f"{method} {target} {version}\r\n" + "".join(
            f"{name}: {value}\r\n" for name, value in enriched
        ) + "\r\n"
        try:
            upstream.settimeout(None)
            upstream.sendall(head.encode("iso-8859-1"))
            if rest:
                upstream.sendall(rest)
            self._pipe(self.request, upstream)
        except OSError:
            try:
                upstream.close()
            except OSError:
                pass

    def _forward_http_raw(
        self,
        method: str,
        target: str,
        version: str,
        headers: list[tuple[str, str]],
        rest: bytes,
        host: str,
        port: int,
    ) -> None:
        try:
            if self.runtime._upstream_parts is not None:
                upstream = self._open_upstream(host, port)
                # For plain HTTP through an upstream proxy, a CONNECT tunnel is
                # used above, so re-send the request inside it.
            else:
                upstream = socket.create_connection((host, port), timeout=SOCKET_TIMEOUT)
            upstream.settimeout(None)
            path = urlsplit(target).path or "/"
            query = urlsplit(target).query
            if query:
                path += "?" + query
            # Both direct connections and CONNECT tunnels to an upstream
            # proxy expect origin-form on the wire.
            request_line = f"{method} {path} {version}\r\n"
            head = request_line + "".join(f"{name}: {value}\r\n" for name, value in headers) + "\r\n"
            upstream.sendall(head.encode("iso-8859-1"))
            if rest:
                upstream.sendall(rest)
            self._pipe(self.request, upstream)
        except OSError:
            self._send_error(502, "upstream unavailable")

    # -- relay -----------------------------------------------------------

    def _pipe(self, client: socket.socket, upstream: socket.socket) -> None:
        sockets = [client, upstream]
        open_reads = set(sockets)
        try:
            while open_reads:
                readable, _, _ = select.select(list(open_reads), [], [], 60)
                if not readable:
                    # Idle keep-alive connection; continue until one side
                    # closes or the peer disappears.
                    continue
                for source in readable:
                    other = upstream if source is client else client
                    try:
                        data = source.recv(65536)
                    except (ConnectionResetError, OSError):
                        data = b""
                    if not data:
                        open_reads.discard(source)
                        try:
                            other.shutdown(socket.SHUT_WR)
                        except OSError:
                            pass
                        continue
                    try:
                        other.sendall(data)
                    except (BrokenPipeError, OSError):
                        return
        finally:
            for sock in sockets:
                try:
                    sock.close()
                except OSError:
                    pass

    def _send_error(self, status: int, message: str) -> None:
        body = f"agent-router: {message}\n".encode("utf-8", "replace")
        header = (
            f"HTTP/1.1 {status} Error\r\n"
            "Content-Type: text/plain; charset=utf-8\r\n"
            f"Content-Length: {len(body)}\r\n"
            "Connection: close\r\n\r\n"
        ).encode("ascii")
        try:
            self.request.sendall(header + body)
        except OSError:
            pass


def make_server(runtime: FrontendRuntime) -> socketserver.ThreadingTCPServer:
    class Handler(ProxyHandler):
        pass

    Handler.runtime = runtime

    class Server(socketserver.ThreadingTCPServer):
        allow_reuse_address = True
        daemon_threads = True

    return Server((runtime.config.listen_host, runtime.config.listen_port), Handler)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Agent Router local proxy frontend")
    parser.add_argument("--listen-host", default="127.0.0.1")
    parser.add_argument("--listen-port", type=int, default=18080)
    parser.add_argument("--mitm-host", default="127.0.0.1")
    parser.add_argument("--mitm-port", type=int, default=18081)
    parser.add_argument("--upstream", default="")
    parser.add_argument("--token-file", default="")
    parser.add_argument("--registry", default="")
    parser.add_argument("--policy", default="")
    parser.add_argument("--log", default="")
    parser.add_argument("--discovery", default="")
    parser.add_argument("--launch-session-id", default="")
    parser.add_argument("--launch-executable", default="")
    parser.add_argument("--launch-name", default="")
    parser.add_argument("--launch-root-pid", type=int, default=None)
    parser.add_argument("--launch-registry", default="")
    parser.add_argument("--pid-file", default="")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    config = FrontendConfig(
        listen_host=args.listen_host,
        listen_port=args.listen_port,
        mitm_host=args.mitm_host,
        mitm_port=args.mitm_port,
        upstream=args.upstream,
        token_file=args.token_file,
        registry_file=args.registry,
        policy_file=args.policy,
        log_file=args.log,
        discovery_file=args.discovery,
        launch_session_id=args.launch_session_id,
        launch_executable=args.launch_executable,
        launch_name=args.launch_name,
        launch_root_pid=args.launch_root_pid,
        launch_registry_file=args.launch_registry,
    )
    runtime = FrontendRuntime(config)
    server = make_server(runtime)
    if args.pid_file:
        Path(args.pid_file).write_text(str(os.getpid()), encoding="utf-8")
    runtime.log(
        "ready",
        listen=f"{config.listen_host}:{config.listen_port}",
        mitm=f"{config.mitm_host}:{config.mitm_port}",
        upstream=config.upstream,
        launch_session_id=config.launch_session_id,
        token=bool(runtime.token),
    )

    def shutdown(_signum: int, _frame: Any) -> None:
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    try:
        server.serve_forever(poll_interval=0.2)
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
