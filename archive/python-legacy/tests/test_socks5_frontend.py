"""Stage-5 tests for the SOCKS5 frontend (router/socks5.py).

Everything runs in-process on loopback: mock origins, a dummy Clash-style
HTTP proxy, a dummy SOCKS5 upstream and a fake internal MITM.  No real
provider, no real system proxy, no TLS interception, no public DNS — mirrors
the stage-2 frontend test ecosystem (imported from tests.test_frontend_proxy).

Covers the stage-5 §F list: no-auth handshake, CONNECT IPv4/IPv6/domain,
upstream HTTP proxy, upstream SOCKS5 with domain passthrough, SOCKS traffic
hitting an Endpoint (fake MITM with token/app headers), unsupported UDP
ASSOCIATE/BIND replies, loopback target protection, gateway-down behaviour
(known endpoint fails closed, unknown passes through) and half-close/cancel
with byte counts.
"""

from __future__ import annotations

import base64
import errno
import json
import socket
import struct
import threading
import time
from contextlib import contextmanager
from pathlib import Path

import pytest

from router.frontend import FrontendRuntime
from router.socks5 import (
    decode_socks5_address,
    failure_code_for,
    make_server,
    peer_is_loopback,
)
from tests.test_frontend_proxy import (
    TEST_TOKEN,
    dummy_clash,
    dummy_socks5,
    fake_mitm,
    free_port,
    make_config,
    raw_echo_origin,
    recv_exact,
)


# -- harness ------------------------------------------------------------------


class Socks5Harness:
    def __init__(self, tmp_path: Path, **overrides):
        config = make_config(tmp_path, **overrides)
        self.runtime = FrontendRuntime(config)
        self.server = make_server(self.runtime)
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


@contextmanager
def socks_harness(tmp_path: Path, **kwargs):
    harness = Socks5Harness(tmp_path, **kwargs)
    try:
        yield harness
    finally:
        harness.stop()


@pytest.fixture()
def echo_origin():
    """A raw-echo TCP origin on 127.0.0.1 (what bytes arrive are sent back)."""
    with raw_echo_origin() as server:
        yield "127.0.0.1", server.port


def socks_connect(port: int) -> socket.socket:
    sock = socket.create_connection(("127.0.0.1", port), timeout=10)
    sock.settimeout(10)
    return sock


def handshake_no_auth(sock: socket.socket) -> None:
    sock.sendall(bytes([0x05, 0x01, 0x00]))
    chosen = recv_exact(sock, 2)
    assert chosen == b"\x05\x00"


def socks_request(
    sock: socket.socket, host_bytes: bytes, atyp: int, port: int, cmd: int = 0x01
) -> bytes:
    sock.sendall(bytes([0x05, cmd, 0x00, atyp]) + host_bytes + struct.pack("!H", port))
    reply = recv_exact(sock, 4)
    # Consume BND.ADDR + BND.PORT so the stream starts clean for the relay.
    reply_atyp = reply[3]
    if reply_atyp == 0x01:
        recv_exact(sock, 4 + 2)
    elif reply_atyp == 0x04:
        recv_exact(sock, 16 + 2)
    elif reply_atyp == 0x03:
        length = recv_exact(sock, 1)[0]
        recv_exact(sock, length + 2)
    return reply


def assert_socks_success(reply: bytes) -> None:
    assert reply[0] == 0x05 and reply[1] == 0x00, f"expected success reply, got {reply.hex()}"


def domain_bytes(name: str) -> bytes:
    encoded = name.encode()
    return bytes([len(encoded)]) + encoded


# -- protocol basics ----------------------------------------------------------


def test_no_auth_handshake_and_connect_ipv4(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(sock, socket.inet_aton(origin_host), 0x01, origin_port)
        assert_socks_success(reply)
        payload = b"hello-socks-ipv4"
        sock.sendall(payload)
        assert recv_exact(sock, len(payload)) == payload
        sock.close()


def test_client_without_noauth_method_rejected(tmp_path):
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        # Only username/password offered; the first version speaks no-auth only.
        sock.sendall(bytes([0x05, 0x01, 0x02]))
        chosen = recv_exact(sock, 2)
        assert chosen == b"\x05\xff"
        sock.close()


def test_bad_version_closes_without_reply(tmp_path):
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        sock.sendall(bytes([0x04, 0x01, 0x00]))  # SOCKS4 greeting
        try:
            data = sock.recv(2)
        except (ConnectionResetError, OSError):
            data = b""
        assert data == b""
        sock.close()


def test_connect_domain(tmp_path, echo_origin):
    _, origin_port = echo_origin
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(sock, domain_bytes("localhost"), 0x03, origin_port)
        assert_socks_success(reply)
        payload = b"hello-socks-domain"
        sock.sendall(payload)
        assert recv_exact(sock, len(payload)) == payload
        sock.close()


def test_connect_ipv6_unreachable_fails_cleanly(tmp_path):
    # A well-formed IPv6 CONNECT to an unreachable port must yield a failure
    # reply, never a fake success (offline: ::1 needs no DNS).
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_pton(socket.AF_INET6, "::1"), 0x04, free_port()
        )
        assert reply[0] == 0x05
        assert reply[1] != 0x00, "unreachable IPv6 target must not report success"
        sock.close()


def test_bind_returns_command_not_supported(tmp_path):
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_aton("127.0.0.1"), 0x01, free_port(), cmd=0x02
        )
        assert reply[1] == 0x07, "BIND must be refused with command-not-supported"
        sock.close()


def test_udp_associate_returns_command_not_supported(tmp_path):
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_aton("127.0.0.1"), 0x01, free_port(), cmd=0x03
        )
        assert reply[1] == 0x07, "UDP ASSOCIATE must be refused with command-not-supported"
        sock.close()


def test_unknown_command_returns_command_not_supported(tmp_path):
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_aton("127.0.0.1"), 0x01, free_port(), cmd=0x7F
        )
        assert reply[1] == 0x07
        sock.close()


def test_unknown_address_type_returns_atyp_not_supported(tmp_path):
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        sock.sendall(bytes([0x05, 0x01, 0x00, 0x09]) + b"\x00" * 6)
        reply = recv_exact(sock, 4)
        assert reply[1] == 0x08
        sock.close()


# -- loopback protection ------------------------------------------------------


def test_connect_to_own_services_refused(tmp_path):
    with socks_harness(tmp_path) as h:
        mitm_port = h.runtime.config.mitm_port
        for target in (h.port, mitm_port):
            sock = socks_connect(h.port)
            handshake_no_auth(sock)
            reply = socks_request(sock, socket.inet_aton("127.0.0.1"), 0x01, target)
            assert reply[1] == 0x02, f"loopback target {target} must be refused"
            sock.close()
        blocked = [r for r in h.records() if r.get("event") == "proxy_loop_blocked"]
        assert len(blocked) >= 2


# -- upstream paths -----------------------------------------------------------


def test_direct_upstream_unknown_target(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with socks_harness(tmp_path, upstream="direct://") as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(sock, socket.inet_aton(origin_host), 0x01, origin_port)
        assert_socks_success(reply)
        payload = b"direct-egress"
        sock.sendall(payload)
        assert recv_exact(sock, len(payload)) == payload
        sock.close()


def test_upstream_http_proxy_carries_target(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with dummy_clash() as clash:
        with socks_harness(tmp_path, upstream=f"http://127.0.0.1:{clash.port}") as h:
            sock = socks_connect(h.port)
            handshake_no_auth(sock)
            reply = socks_request(
                sock, socket.inet_aton(origin_host), 0x01, origin_port
            )
            assert_socks_success(reply)
            payload = b"via-clash"
            sock.sendall(payload)
            assert recv_exact(sock, len(payload)) == payload
            sock.close()
            assert f"{origin_host}:{origin_port}" in clash.targets


def test_upstream_socks5_preserves_domain(tmp_path, echo_origin):
    """A domain target must reach the SOCKS5 upstream un-resolved (ATYP=0x03)."""
    _, origin_port = echo_origin
    with dummy_socks5() as upstream:
        with socks_harness(
            tmp_path, upstream=f"socks5://127.0.0.1:{upstream.port}"
        ) as h:
            sock = socks_connect(h.port)
            handshake_no_auth(sock)
            reply = socks_request(
                sock, domain_bytes("localhost"), 0x03, origin_port
            )
            assert_socks_success(reply)
            payload = b"domain-via-socks-upstream"
            sock.sendall(payload)
            assert recv_exact(sock, len(payload)) == payload
            sock.close()
            assert f"localhost:{origin_port}" in upstream.targets


def test_upstream_socks5_ipv4_target(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with dummy_socks5() as upstream:
        with socks_harness(
            tmp_path, upstream=f"socks5://127.0.0.1:{upstream.port}"
        ) as h:
            sock = socks_connect(h.port)
            handshake_no_auth(sock)
            reply = socks_request(
                sock, socket.inet_aton(origin_host), 0x01, origin_port
            )
            assert_socks_success(reply)
            payload = b"ipv4-via-socks-upstream"
            sock.sendall(payload)
            assert recv_exact(sock, len(payload)) == payload
            sock.close()
            assert f"{origin_host}:{origin_port}" in upstream.targets


def test_upstream_connection_refused_reply_code(tmp_path):
    dead_port = free_port()
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(sock, socket.inet_aton("127.0.0.1"), 0x01, dead_port)
        assert reply[1] != 0x00
        sock.close()


# -- policy chain -------------------------------------------------------------


def test_known_endpoint_goes_to_mitm_with_token(tmp_path):
    with fake_mitm() as mitm:
        with socks_harness(tmp_path, mitm_port=mitm.port) as h:
            sock = socks_connect(h.port)
            handshake_no_auth(sock)
            reply = socks_request(sock, domain_bytes("api.anthropic.com"), 0x03, 443)
            assert_socks_success(reply)
            payload = b"tls-handshake-bytes"
            sock.sendall(payload)
            assert recv_exact(sock, len(payload)) == payload
            sock.close()
            heads = mitm.connect_heads()
            assert heads, "known endpoint must reach the internal MITM"
            assert heads[0]["request_line"] == "CONNECT api.anthropic.com:443 HTTP/1.1"
            headers = {k.lower(): v for k, v in heads[0]["headers"]}
            assert headers.get("x-agent-router-token") == TEST_TOKEN
            app = json.loads(urlsafe_b64_decode(headers["x-agent-router-app"]))
            assert app["entry"] == "socks5"
            decisions = [r for r in h.records() if r.get("event") == "decision"]
            assert decisions and decisions[0]["decision"] == "gateway"


def test_global_bypass_stays_raw(tmp_path, echo_origin):
    """A global-bypass host routes raw (no MITM) even when it is a domain."""
    _, origin_port = echo_origin
    policy = {"global_bypass_hosts": ["localhost"]}
    with socks_harness(tmp_path, policy=policy) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(sock, domain_bytes("localhost"), 0x03, origin_port)
        assert_socks_success(reply)
        payload = b"bypassed-raw"
        sock.sendall(payload)
        assert recv_exact(sock, len(payload)) == payload
        sock.close()
        decisions = [r for r in h.records() if r.get("event") == "decision"]
        assert decisions
        assert decisions[0]["decision"] != "gateway", "bypass host must not enter MITM"
        assert decisions[0]["reason"] == "global_bypass"


def test_mitm_down_known_endpoint_fails_closed(tmp_path):
    dead_mitm = free_port()
    with socks_harness(tmp_path, mitm_port=dead_mitm) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(sock, domain_bytes("api.anthropic.com"), 0x03, 443)
        assert reply[1] != 0x00, "known endpoint with dead MITM must fail closed"
        sock.close()


def test_mitm_down_unknown_target_still_passes_through(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    dead_mitm = free_port()
    with socks_harness(tmp_path, mitm_port=dead_mitm) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_aton(origin_host), 0x01, origin_port
        )
        assert_socks_success(reply)
        payload = b"ordinary-traffic"
        sock.sendall(payload)
        assert recv_exact(sock, len(payload)) == payload
        sock.close()


# -- relay semantics ----------------------------------------------------------


def test_half_close_with_byte_counts(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_aton(origin_host), 0x01, origin_port
        )
        assert_socks_success(reply)
        payload = b"half-close-payload"
        sock.sendall(payload)
        assert recv_exact(sock, len(payload)) == payload
        sock.shutdown(socket.SHUT_WR)
        closed = _wait_for_closed(h)
        assert closed is not None, "relay must finish after half-close"
        assert closed["bytes_to_upstream"] >= len(payload)
        assert closed["bytes_to_client"] >= len(payload)
        sock.close()


def test_client_cancel_midstream(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with socks_harness(tmp_path) as h:
        sock = socks_connect(h.port)
        handshake_no_auth(sock)
        reply = socks_request(
            sock, socket.inet_aton(origin_host), 0x01, origin_port
        )
        assert_socks_success(reply)
        sock.sendall(b"cancelled")
        sock.close()  # abrupt cancel
        assert _wait_for_closed(h) is not None
        # The entry keeps serving new connections afterwards.
        sock2 = socks_connect(h.port)
        handshake_no_auth(sock2)
        sock2.close()


def _wait_for_closed(harness: Socks5Harness, timeout: float = 5.0) -> dict | None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        closed = [r for r in harness.records() if r.get("event") == "connection.closed"]
        if closed:
            return closed[-1]
        time.sleep(0.05)
    return None


# -- helper units -------------------------------------------------------------


def test_peer_is_loopback():
    assert peer_is_loopback(("127.0.0.1", 5))
    assert peer_is_loopback(("::1", 5))
    assert peer_is_loopback(("localhost", 5))
    assert not peer_is_loopback(("10.1.2.3", 5))
    assert not peer_is_loopback(None)


def test_decode_socks5_address():
    assert decode_socks5_address(0x01, socket.inet_aton("1.2.3.4")) == "1.2.3.4"
    assert decode_socks5_address(0x03, b"abra") == "abra"
    v6 = socket.inet_pton(socket.AF_INET6, "::1")
    assert decode_socks5_address(0x04, v6) == "::1"
    with pytest.raises(ValueError):
        decode_socks5_address(0x03, b"")
    with pytest.raises(ValueError):
        decode_socks5_address(0x03, b"x" * 300)
    with pytest.raises(ValueError):
        decode_socks5_address(0x42, b"")


def test_failure_code_mapping():
    assert failure_code_for(OSError(errno.ECONNREFUSED, "refused")) == 0x05
    assert failure_code_for(OSError(errno.EHOSTUNREACH, "no host")) == 0x04
    assert failure_code_for(OSError(errno.ENETUNREACH, "no net")) == 0x03
    assert failure_code_for(OSError("generic")) == 0x01


# -- upstream explicitness / loop protection ----------------------------------


def test_upstream_must_be_explicit(tmp_path):
    """`auto`/`system` are rejected for the SOCKS entry exactly like the HTTP
    frontend — the SOCKS5 frontend never consults the macOS system proxy."""
    for bad in ("auto", "system"):
        config = make_config(tmp_path, upstream=bad)
        with pytest.raises(ValueError, match="upstream must be explicit"):
            FrontendRuntime(config)


def test_upstream_port_colliding_with_service_port_rejected(tmp_path):
    """An upstream pointing at a QioQio service port is a proxy-loop config
    error and must fail at construction, never at request time."""
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    service_port = listener.getsockname()[1]
    listener.close()
    config = make_config(
        tmp_path,
        upstream=f"http://127.0.0.1:{service_port}",
        reserved_ports=(service_port,),
    )
    with pytest.raises(ValueError, match="proxy loop"):
        FrontendRuntime(config)


def test_upstream_port_not_conflicting_is_accepted(tmp_path, echo_origin):
    origin_host, origin_port = echo_origin
    with socks_harness(tmp_path, upstream=f"http://127.0.0.1:{origin_port}") as h:
        # Same port as the origin but not a QioQio service port: legal config
        # (the dummy origin merely won't answer CONNECT; construction alone is
        # what this test asserts).
        assert h.runtime.upstream_manager is not None


def urlsafe_b64_decode(value: str) -> bytes:
    padded = value + "=" * (-len(value) % 4)
    return base64.urlsafe_b64decode(padded.encode("ascii"))
