"""Small network health probes.

Three states are deliberately kept separate:

  proxy_configured   the System Proxy dictionary points where we expect
  upstream_reachable the configured HTTP proxy (Clash) accepts a request
  internet_reachable a real HTTPS request succeeds through the intended path

Restoring a proxy dictionary does not prove that the network works.
"""

from __future__ import annotations

import socket
import time
import urllib.error
import urllib.request
from typing import Any
from urllib.parse import urlsplit

DEFAULT_PROBE_URL = "https://www.apple.com/library/test/success.html"


def tcp_check(host: str, port: int, timeout: float = 2.0) -> bool:
    if not host or not port:
        return False
    try:
        with socket.create_connection((host, int(port)), timeout=timeout):
            return True
    except OSError:
        return False


def http_probe(
    url: str = DEFAULT_PROBE_URL,
    *,
    proxy: str | None = None,
    timeout: float = 5.0,
) -> dict[str, Any]:
    started = time.time()
    handlers: list[Any] = []
    if proxy:
        handlers.append(urllib.request.ProxyHandler({"http": proxy, "https": proxy}))
    else:
        handlers.append(urllib.request.ProxyHandler({}))
    opener = urllib.request.build_opener(*handlers)
    request = urllib.request.Request(url, headers={"User-Agent": "agent-router-health/1"})
    try:
        with opener.open(request, timeout=timeout) as response:
            response.read(1024)
            return {
                "ok": 200 <= response.status < 400,
                "status": response.status,
                "elapsed_ms": round((time.time() - started) * 1000, 1),
                "url": url,
                "proxy": bool(proxy),
            }
    except urllib.error.HTTPError as exc:
        return {
            "ok": 200 <= exc.code < 500,
            "status": exc.code,
            "elapsed_ms": round((time.time() - started) * 1000, 1),
            "url": url,
            "proxy": bool(proxy),
            "error": f"HTTP {exc.code}",
        }
    except (urllib.error.URLError, OSError, ValueError) as exc:
        return {
            "ok": False,
            "status": None,
            "elapsed_ms": round((time.time() - started) * 1000, 1),
            "url": url,
            "proxy": bool(proxy),
            "error": str(exc)[:300],
        }


def check_network(*, upstream: str = "", timeout: float = 4.0) -> dict[str, Any]:
    upstream_url = upstream.strip()
    upstream_reachable: bool | None = None
    upstream_probe: dict[str, Any] | None = None
    if upstream_url and upstream_url not in ("none", "direct"):
        parts = urlsplit(upstream_url)
        if parts.hostname and parts.port:
            upstream_reachable = tcp_check(parts.hostname, parts.port, timeout)
        upstream_probe = http_probe(proxy=upstream_url, timeout=timeout)
        if upstream_probe.get("ok"):
            upstream_reachable = True

    direct = http_probe(timeout=timeout)
    through_upstream = upstream_probe if upstream_probe and upstream_probe.get("ok") else None
    return {
        "checked_at": time.time(),
        "direct_reachable": bool(direct.get("ok")),
        "upstream_reachable": upstream_reachable,
        "internet_reachable": bool(direct.get("ok") or through_upstream),
        "direct": direct,
        "upstream": upstream_probe,
    }


def gateway_health(gateway_url: str = "http://127.0.0.1:8787", timeout: float = 2.0) -> dict[str, Any]:
    url = gateway_url.rstrip("/") + "/health"
    return http_probe(url, timeout=timeout)
