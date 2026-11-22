"""SOCKS5 frontend for QioQio (stage 5, task book §C).

A loopback-only, no-auth SOCKS5 TCP CONNECT entry (default 127.0.0.1:18083,
configured via ``PortsConfig.socks`` / ``socksEnabled``).  It reuses the exact
same decision chain and upstream manager as the HTTP frontend:

  * pre-TLS policy: ``EndpointRegistry.host_match`` + ``BypassPolicy.pre_tls``
    (the canonical PolicyEvaluator's legacy view);
  * known LLM endpoint -> CONNECT to the internal mitmproxy with the private
    token and app metadata (the same MITM chain as the HTTP frontend);
  * unknown / bypass -> raw tunnel through the shared ``UpstreamManager``
    (explicit http/socks5/direct upstream only, never the system proxy);
  * domain targets are handed to the upstream proxy un-resolved
    (RFC 1928 ATYP=0x03) so DNS is not leaked locally; direct egress must
    resolve (no proxy to carry the name).

Not implemented on purpose (first version): UDP ASSOCIATE and BIND.  They are
answered with the correct RFC 1928 reply code (0x07 command not supported),
never with a fake success.
"""

from __future__ import annotations

import argparse
import errno
import os
import select
import signal
import socket
import socketserver
import struct
import sys
import threading
from pathlib import Path
from typing import Any

from router.frontend import (
    SOCKET_TIMEOUT,
    FrontendConfig,
    FrontendRuntime,
    _b64_json,
    _parse_reserved_ports,
    _read_head,
    _validate_authority,
)
from router.upstream import recv_exact

from router.frontend import (
    SOCKET_TIMEOUT,
    FrontendConfig,
    FrontendRuntime,
    _b64_json,
    _read_head,
    _validate_authority,
)
from router.upstream import recv_exact

# RFC 1928 reply codes
REP_SUCCEEDED = 0x00
REP_GENERAL_FAILURE = 0x01
REP_NOT_ALLOWED = 0x02
REP_NETWORK_UNREACHABLE = 0x03
REP_HOST_UNREACHABLE = 0x04
REP_CONNECTION_REFUSED = 0x05
REP_COMMAND_NOT_SUPPORTED = 0x07
REP_ADDRESS_TYPE_NOT_SUPPORTED = 0x08

CMD_CONNECT = 0x01
CMD_BIND = 0x02
CMD_UDP_ASSOCIATE = 0x03

SUPPORTED_COMMANDS = {CMD_CONNECT: "CONNECT"}


def peer_is_loopback(peer: Any) -> bool:
    """True when the client address is loopback (testable without a socket)."""
    try:
        host = str(peer[0])
    except (TypeError, IndexError):
        return False
    return host.startswith("127.") or host in ("localhost", "::1")


def decode_socks5_address(atyp: int, payload: bytes) -> str:
    """Decode ATYP + address bytes (without the domain length prefix) into a
    host string.  No DNS resolution happens here."""
    if atyp == 0x01:
        if len(payload) != 4:
            raise ValueError("IPv4 address must be 4 bytes")
        return socket.inet_ntop(socket.AF_INET, payload)
    if atyp == 0x04:
        if len(payload) != 16:
            raise ValueError("IPv6 address must be 16 bytes")
        return socket.inet_ntop(socket.AF_INET6, payload)
    if atyp == 0x03:
        if not 1 <= len(payload) <= 255:
            raise ValueError("domain name length out of range")
        try:
            name = payload.decode("idna")
        except UnicodeError as exc:
            raise ValueError(f"undecodable domain name: {exc}") from exc
        if not name or len(name) > 253:
            raise ValueError("domain name length out of range")
        return name
    raise ValueError(f"unsupported address type {atyp}")


def failure_code_for(exc: OSError) -> int:
    """Map a socket error to the closest RFC 1928 reply code."""
    code = getattr(exc, "errno", None)
    if code in (errno.ECONNREFUSED,):
        return REP_CONNECTION_REFUSED
    if code in (errno.EHOSTUNREACH,):
        return REP_HOST_UNREACHABLE
    if code in (errno.ENETUNREACH,):
        return REP_NETWORK_UNREACHABLE
    return REP_GENERAL_FAILURE


def success_reply() -> bytes:
    # BND.ADDR 0.0.0.0:0 — the client ignores it for CONNECT.
    return b"\x05\x00\x00\x01" + socket.inet_aton("0.0.0.0") + struct.pack("!H", 0)


def failure_reply(code: int) -> bytes:
    return b"\x05" + bytes([code & 0xFF]) + b"\x00\x01" + socket.inet_aton("0.0.0.0") + struct.pack("!H", 0)


def relay(
    client: socket.socket,
    upstream: socket.socket,
    counters: dict[str, int],
) -> str:
    """Bidirectional byte relay with backpressure and half-close.

    Same semantics as the verified HTTP frontend relay (select-based, sendall
    backpressure, EOF half-closes the peer's write side so SSE/WS close
    patterns keep working).  Returns the close reason.
    """

    sockets = [client, upstream]
    open_reads = set(sockets)
    try:
        while open_reads:
            readable, _, _ = select.select(list(open_reads), [], [], 60)
            if not readable:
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
                    return "peer_write_error"
                if source is client:
                    counters["bytes_to_upstream"] += len(data)
                else:
                    counters["bytes_to_client"] += len(data)
    finally:
        for sock in sockets:
            try:
                sock.close()
            except OSError:
                pass
    return "done"


class Socks5Handler(socketserver.BaseRequestHandler):
    runtime: FrontendRuntime

    def setup(self) -> None:
        self.request.settimeout(SOCKET_TIMEOUT)
        self.connection_id = self.runtime.next_connection_id()
        self.counters = {"bytes_to_upstream": 0, "bytes_to_client": 0}
        self.close_reason = "done"

    def handle(self) -> None:
        peer = self.request.getpeername()
        if not peer_is_loopback(peer):
            # Never serve a non-loopback client; the entry is local by design.
            self.close_reason = "non_loopback_client"
            try:
                self.request.sendall(failure_reply(REP_NOT_ALLOWED))
            except OSError:
                pass
            return
        peer_port = int(peer[1]) if len(peer) > 1 else 0
        self.runtime.log(
            "connection.open",
            entry="socks5",
            connection_id=self.connection_id,
            peer_port=peer_port,
        )
        try:
            self._handle_socks(peer_port)
        except OSError as exc:
            self.close_reason = f"socket_error:{getattr(exc, 'errno', '')}"

    def finish(self) -> None:
        try:
            super().finish()
        finally:
            self.runtime.log(
                "connection.closed",
                entry="socks5",
                connection_id=self.connection_id,
                reason=self.close_reason,
                bytes_to_upstream=self.counters["bytes_to_upstream"],
                bytes_to_client=self.counters["bytes_to_client"],
            )

    # -- SOCKS5 protocol ---------------------------------------------------

    def _reply(self, code: int) -> None:
        try:
            self.request.sendall(success_reply() if code == REP_SUCCEEDED else failure_reply(code))
        except OSError:
            pass

    def _handle_socks(self, peer_port: int) -> None:
        # -- method negotiation (no-auth only) --
        head = recv_exact(self.request, 2)
        version, nmethods = head[0], head[1]
        if version != 0x05:
            self.close_reason = "bad_version"
            return
        methods = recv_exact(self.request, nmethods) if nmethods else b""
        if 0x00 not in methods:
            # 0xFF = no acceptable methods; the first version only speaks
            # no-auth and never accepts credentials.
            self.close_reason = "no_acceptable_auth"
            self._reply(0xFF)
            return
        self.request.sendall(b"\x05\x00")

        # -- request --
        req = recv_exact(self.request, 4)
        version, command, _reserved, atyp = req[0], req[1], req[2], req[3]
        if version != 0x05:
            self.close_reason = "bad_request_version"
            return
        if command not in SUPPORTED_COMMANDS:
            self.close_reason = "command_not_supported"
            self.runtime.log(
                "socks.command_unsupported",
                entry="socks5",
                connection_id=self.connection_id,
                command=command,
            )
            self._reply(REP_COMMAND_NOT_SUPPORTED)
            return
        if atyp == 0x01:
            payload = recv_exact(self.request, 4 + 2)
            addr_bytes, port_bytes = payload[:4], payload[4:]
        elif atyp == 0x04:
            payload = recv_exact(self.request, 16 + 2)
            addr_bytes, port_bytes = payload[:16], payload[16:]
        elif atyp == 0x03:
            length = recv_exact(self.request, 1)[0]
            payload = recv_exact(self.request, length + 2)
            addr_bytes, port_bytes = payload[:length], payload[length:]
        else:
            self.close_reason = "address_type_not_supported"
            self._reply(REP_ADDRESS_TYPE_NOT_SUPPORTED)
            return
        try:
            host = decode_socks5_address(atyp, addr_bytes)
        except ValueError as exc:
            self.close_reason = "bad_address"
            self._reply(REP_GENERAL_FAILURE)
            self.runtime.log(
                "socks.bad_target",
                entry="socks5",
                connection_id=self.connection_id,
                atyp=atyp,
                error=str(exc),
            )
            return
        port = struct.unpack("!H", port_bytes)[0]
        if not 1 <= port <= 65535:
            self.close_reason = "bad_port"
            self._reply(REP_GENERAL_FAILURE)
            return
        try:
            _validate_authority(host, port)
        except ValueError as exc:
            self.close_reason = "bad_target"
            self.runtime.log(
                "socks.bad_target",
                entry="socks5",
                connection_id=self.connection_id,
                host=host,
                port=port,
                error=str(exc),
            )
            self._reply(REP_GENERAL_FAILURE)
            return
        if self.runtime.is_forbidden_local_target(host, port):
            self.close_reason = "proxy_loop_target"
            self.runtime.log(
                "proxy_loop_blocked",
                entry="socks5",
                connection_id=self.connection_id,
                host=host,
                port=port,
            )
            self._reply(REP_NOT_ALLOWED)
            return
        self.runtime.log(
            "socks.request",
            entry="socks5",
            connection_id=self.connection_id,
            command=SUPPORTED_COMMANDS[command],
            atyp=atyp,
            host=host,
            port=port,
        )
        self._connect(host, port, peer_port)

    # -- policy + tunnels (same chain as the HTTP frontend) ----------------

    def _connect(self, host: str, port: int, peer_port: int) -> None:
        runtime = self.runtime
        app = runtime.app_identity(peer_port)
        endpoint_rule = runtime.registry.host_match(host, port)
        decision = runtime.policy.pre_tls(app, host, port, endpoint_rule)
        runtime.discovery.observe(app, host=host, policy=decision.app_policy)
        runtime.log(
            "decision",
            entry="socks5",
            connection_id=self.connection_id,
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
            self._mitm_tunnel(host, port, app, decision)
        else:
            self._raw_tunnel(host, port)

    def _mitm_tunnel(self, host: str, port: int, app: Any, decision: Any) -> bool:
        """Route a known endpoint into the same internal MITM chain."""
        runtime = self.runtime
        try:
            upstream = socket.create_connection(
                (runtime.config.mitm_host, runtime.config.mitm_port),
                timeout=SOCKET_TIMEOUT,
            )
        except OSError as exc:
            self.close_reason = "mitm_unavailable"
            self.runtime.log(
                "socks.upstream_error",
                entry="socks5",
                connection_id=self.connection_id,
                stage="mitm",
                error=str(exc),
            )
            self._reply(REP_GENERAL_FAILURE)
            return False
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
                "entry": "socks5",
            }
        )
        lines = [
            f"CONNECT {host}:{port} HTTP/1.1",
            f"Host: {host}:{port}",
            "Proxy-Connection: keep-alive",
        ]
        if runtime.token:
            lines.append(f"X-Agent-Router-Token: {runtime.token}")
        lines.append(f"X-Agent-Router-App: {payload}")
        lines.append(f"X-Agent-Router-Client-Port: {self.request.getpeername()[1]}")
        lines.append(f"X-Agent-Router-Connection-Id: {self.connection_id}")
        try:
            upstream.sendall(("\r\n".join(lines) + "\r\n\r\n").encode("ascii"))
            response = recv_head_line(upstream)
            if response is None or " 200 " not in response:
                self.close_reason = "mitm_refused"
                self._reply(REP_GENERAL_FAILURE)
                upstream.close()
                return False
            upstream.settimeout(None)
            self._reply(REP_SUCCEEDED)
            self.close_reason = relay(self.request, upstream, self.counters)
            return True
        except OSError as exc:
            self.close_reason = "mitm_tunnel_error"
            self.runtime.log(
                "socks.upstream_error",
                entry="socks5",
                connection_id=self.connection_id,
                stage="mitm",
                error=str(exc),
            )
            try:
                upstream.close()
            except OSError:
                pass
            try:
                self._reply(REP_GENERAL_FAILURE)
            except OSError:
                pass
            return False

    def _raw_tunnel(self, host: str, port: int) -> bool:
        runtime = self.runtime
        try:
            # preserve_domain: hand the name to the upstream proxy; DNS is
            # only hit locally for explicit direct egress.
            upstream = runtime.upstream_manager.open_tunnel(host, port, preserve_domain=True)
        except OSError as exc:
            self.close_reason = "upstream_unavailable"
            self.runtime.log(
                "socks.upstream_error",
                entry="socks5",
                connection_id=self.connection_id,
                stage="egress",
                error=str(exc),
            )
            self._reply(failure_code_for(exc))
            return False
        self._reply(REP_SUCCEEDED)
        self.close_reason = relay(self.request, upstream, self.counters)
        return True


def recv_head_line(sock: socket.socket) -> str | None:
    """Read the MITM proxy's CONNECT response head; return its status line."""
    result = _read_head(sock)
    if result is None:
        return None
    return result[0].split(b"\r\n", 1)[0].decode("iso-8859-1")


def make_server(runtime: FrontendRuntime) -> socketserver.ThreadingTCPServer:
    class Handler(Socks5Handler):
        pass

    Handler.runtime = runtime

    class Server(socketserver.ThreadingTCPServer):
        allow_reuse_address = True
        daemon_threads = True

    return Server((runtime.config.listen_host, runtime.config.listen_port), Handler)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Agent Router SOCKS5 frontend")
    parser.add_argument("--listen-host", default="127.0.0.1")
    parser.add_argument("--listen-port", type=int, default=18083)
    parser.add_argument("--mitm-host", default="127.0.0.1")
    parser.add_argument("--mitm-port", type=int, default=18081)
    parser.add_argument("--upstream", default="")
    parser.add_argument("--token-file", default="")
    parser.add_argument("--registry", default="")
    parser.add_argument("--policy", default="")
    parser.add_argument("--log", default="")
    parser.add_argument("--discovery", default="")
    parser.add_argument(
        "--reserved-ports",
        default="",
        help="comma-separated other QioQio service ports (frontend/gateway/control); "
        "upstream must not collide with them and loopback CONNECT targets "
        "pointing at them are rejected",
    )
    parser.add_argument("--pid-file", default="")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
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
            reserved_ports=_parse_reserved_ports(args.reserved_ports),
        )
        runtime = FrontendRuntime(config)
    except (ValueError, OSError) as exc:
        print(f"agent-router socks5: configuration error: {exc}", file=sys.stderr)
        return 2
    server = make_server(runtime)
    if args.pid_file:
        Path(args.pid_file).write_text(str(os.getpid()), encoding="utf-8")
    runtime.log(
        "ready",
        entry="socks5",
        listen=f"{config.listen_host}:{config.listen_port}",
        mitm=f"{config.mitm_host}:{config.mitm_port}",
        upstream=config.upstream,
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
