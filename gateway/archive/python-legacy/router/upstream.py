"""Unified explicit-upstream connector shared by the HTTP and SOCKS5 frontends.

Stage 5 (docs/implementation/06_STAGE_5_SYSTEM_PROXY_AND_SOCKS5.md §C): both
frontend entries must reach Clash (HTTP proxy), a SOCKS5 proxy or the direct
egress through *one* upstream manager, never through per-frontend divergent
implementations, and never by consulting the macOS system proxy implicitly.

The HTTP CONNECT and SOCKS5 client code below is the verified stage-2
implementation moved out of ``router/frontend.py`` unchanged, plus one new
capability: ``preserve_domain=True`` sends a domain-name target (RFC 1928
ATYP=0x03) to a SOCKS5 upstream without resolving it locally, so a SOCKS5
frontend does not leak DNS queries (stage-5 §C "域名尽量不到本地解析").

Accepted upstream values (identical rules as ``FrontendRuntime``):
  * ``""`` / ``direct://``            -> direct egress
  * ``http://host[:port][@user:pwd]`` -> HTTP CONNECT upstream
  * ``socks5://host[:port][@user:pwd]`` (``socks5h`` synonym) -> SOCKS5 upstream
  * anything else (``auto``, ``system``) -> rejected
"""

from __future__ import annotations

import base64
import socket
import struct
from typing import Any
from urllib.parse import unquote, urlsplit

DEFAULT_UPSTREAM_TIMEOUT = 15.0


def recv_exact(sock: socket.socket, count: int) -> bytes:
    """Read exactly ``count`` bytes; a short read means the peer died."""
    data = b""
    while len(data) < count:
        chunk = sock.recv(count - len(data))
        if not chunk:
            raise OSError("upstream closed mid-reply")
        data += chunk
    return data


class UpstreamManager:
    """Opens TCP tunnels through the explicitly configured upstream."""

    def __init__(
        self,
        parts: Any = None,
        scheme: str = "",
        timeout: float = DEFAULT_UPSTREAM_TIMEOUT,
    ):
        # ``parts`` is a SplitResult (or None for direct egress); ``scheme`` is
        # "http" or "socks5".  Constructed by ``from_url`` or by a runtime that
        # has already validated the URL (FrontendRuntime).
        self._parts = parts
        self.scheme = scheme
        self.timeout = timeout

    @classmethod
    def from_url(cls, url: str, timeout: float = DEFAULT_UPSTREAM_TIMEOUT) -> "UpstreamManager":
        """Parse and validate an explicit upstream URL; reject anything else."""
        parts = urlsplit(url) if url else None
        scheme = ""
        if parts is not None:
            found = (parts.scheme or "").lower()
            if found in ("", "direct"):
                if parts.hostname or parts.path not in ("", "/", None):
                    raise ValueError(
                        "upstream must be explicit: http://host:port, socks5://host:port, direct:// or empty"
                    )
                parts = None
            elif found in ("http", "socks5", "socks5h"):
                if not parts.hostname or not parts.port:
                    raise ValueError(f"{found} upstream requires host and port")
                scheme = "socks5" if found.startswith("socks5") else "http"
            else:
                raise ValueError(
                    "upstream must be explicit: http://host:port, socks5://host:port, direct:// or empty"
                )
        return cls(parts, scheme, timeout)

    @property
    def is_direct(self) -> bool:
        return self._parts is None or not self._parts.hostname

    def open_tunnel(self, host: str, port: int, *, preserve_domain: bool = False) -> socket.socket:
        """Open a tunnel to ``host:port`` through the configured upstream.

        ``preserve_domain`` (SOCKS5 frontend): never resolve a domain locally;
        hand it to the upstream proxy instead.  Direct egress has no proxy to
        carry the name, so resolution is unavoidable there.
        """
        if self.is_direct:
            sock = socket.create_connection((host, port), timeout=self.timeout)
            sock.settimeout(None)
            return sock
        if self.scheme == "socks5":
            return self._open_socks5(host, port, preserve_domain=preserve_domain)
        return self._open_http_connect(host, port)

    # -- HTTP CONNECT upstream (verified stage-2 implementation) ----------

    def _open_http_connect(self, host: str, port: int) -> socket.socket:
        parts = self._parts
        sock = socket.create_connection(
            (parts.hostname, parts.port or 80), timeout=self.timeout
        )
        authority = f"{host}:{port}"
        headers = [f"CONNECT {authority} HTTP/1.1", f"Host: {authority}"]
        if parts.username:
            user = unquote(parts.username)
            password = unquote(parts.password or "")
            token = _basic_token(user, password)
            headers.append(f"Proxy-Authorization: Basic {token}")
        try:
            sock.sendall(("\r\n".join(headers) + "\r\n\r\n").encode("ascii"))
            response = _read_head(sock)
            if response is None:
                raise OSError("upstream proxy closed during CONNECT")
            status = response[0].split(b"\r\n", 1)[0].decode("iso-8859-1")
            if " 200 " not in status:
                raise OSError(f"upstream proxy refused CONNECT: {status}")
            sock.settimeout(None)
            return sock
        except OSError:
            try:
                sock.close()
            except OSError:
                pass
            raise

    # -- SOCKS5 upstream (verified stage-2 implementation + ATYP=domain) --

    def _open_socks5(self, host: str, port: int, *, preserve_domain: bool = False) -> socket.socket:
        parts = self._parts
        sock = socket.create_connection(
            (parts.hostname, parts.port or 1080), timeout=self.timeout
        )
        try:
            if parts.username:
                methods = bytes([0x05, 0x02, 0x00, 0x02])
            else:
                methods = bytes([0x05, 0x01, 0x00])
            sock.sendall(methods)
            chosen = sock.recv(2)
            if len(chosen) != 2 or chosen[0] != 0x05:
                raise OSError("bad SOCKS5 greeting response")
            if chosen[1] == 0x02:
                user = unquote(parts.username).encode("utf-8")
                password = unquote(parts.password or "").encode("utf-8")
                sock.sendall(
                    bytes([0x01, len(user)]) + user + bytes([len(password)]) + password
                )
                auth = sock.recv(2)
                if len(auth) != 2 or auth[1] != 0x00:
                    raise OSError("SOCKS5 authentication failed")
            elif chosen[1] != 0x00:
                raise OSError(f"SOCKS5 upstream refused methods: {chosen[1]}")
            atyp, addr_bytes = _encode_target(host, port, preserve_domain=preserve_domain)
            request = bytes([0x05, 0x01, 0x00, atyp]) + addr_bytes + struct.pack("!H", port)
            sock.sendall(request)
            reply = recv_exact(sock, 4)
            if reply[0] != 0x05:
                raise OSError("bad SOCKS5 reply header")
            if reply[1] != 0x00:
                raise OSError(f"SOCKS5 CONNECT failed with code {reply[1]}")
            # Consume BND.ADDR + BND.PORT so the stream starts clean.
            atyp_reply = reply[3]
            if atyp_reply == 0x01:
                recv_exact(sock, 4 + 2)
            elif atyp_reply == 0x04:
                recv_exact(sock, 16 + 2)
            elif atyp_reply == 0x03:
                length = recv_exact(sock, 1)[0]
                recv_exact(sock, length + 2)
            else:
                raise OSError(f"bad SOCKS5 reply address type {atyp_reply}")
            sock.settimeout(None)
            return sock
        except OSError:
            try:
                sock.close()
            except OSError:
                pass
            raise


# -- small helpers shared with the frontends -------------------------------


def _basic_token(user: str, password: str) -> str:
    return base64.b64encode(f"{user}:{password}".encode()).decode("ascii")


def _read_head(sock: socket.socket, max_head: int = 64 * 1024) -> tuple[bytes, bytes] | None:
    data = b""
    while b"\r\n\r\n" not in data:
        if len(data) > max_head:
            return None
        chunk = sock.recv(4096)
        if not chunk:
            return None
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    return head + b"\r\n\r\n", rest


def encode_socks5_target(host: str, port: int) -> tuple[int, bytes]:
    """Encode host:port as an RFC 1928 request address (no DNS involved)."""
    return _encode_target(host, port, preserve_domain=True)


def _encode_target(host: str, port: int, *, preserve_domain: bool) -> tuple[int, bytes]:
    try:
        packed = socket.inet_pton(socket.AF_INET, host)
        return 0x01, packed
    except OSError:
        pass
    try:
        packed = socket.inet_pton(socket.AF_INET6, host)
        return 0x04, packed
    except OSError:
        pass
    if preserve_domain:
        name = host.rstrip(".").encode("idna")
        if not 1 <= len(name) <= 255:
            raise OSError(f"domain name length out of range: {len(name)}")
        return 0x03, bytes([len(name)]) + name
    # Legacy behavior (HTTP frontend through a SOCKS5 upstream): resolve
    # locally and send the IP literal.
    try:
        addr = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
        family, _, _, _, sockaddr = addr[0]
    except socket.gaierror as exc:
        raise OSError(f"cannot resolve CONNECT host: {exc}") from exc
    if family == socket.AF_INET:
        return 0x01, socket.inet_pton(socket.AF_INET, sockaddr[0])
    if family == socket.AF_INET6:
        return 0x04, socket.inet_pton(socket.AF_INET6, sockaddr[0])
    raise OSError("unsupported address family")
