"""Upstream egress probes used to verify Clash/Mihomo coexistence.

The mock gateway itself does not need the internet.  A real gateway would call
a provider; this probe proves that the same process can reach provider hosts
through the user's existing Clash system proxy without changing Clash config.
"""

from __future__ import annotations

import os
import re
import ssl
import subprocess
import time
import urllib.error
import urllib.request
from typing import Any


def _scutil_proxy_value(text: str, key: str) -> str | None:
    match = re.search(rf"^\s*{re.escape(key)}\s*:\s*(\S+)\s*$", text, re.MULTILINE)
    return match.group(1) if match else None


def detect_system_proxy() -> str | None:
    """Return the macOS system HTTP(S) proxy URL, if enabled.

    Only HTTP/HTTPS proxies are returned because urllib can use them without
    extra dependencies.  SOCKS is reported as unavailable rather than silently
    bypassing the user's network policy.
    """

    env_proxy = (
        os.environ.get("HTTPS_PROXY")
        or os.environ.get("https_proxy")
        or os.environ.get("HTTP_PROXY")
        or os.environ.get("http_proxy")
    )
    if env_proxy:
        return env_proxy

    try:
        output = subprocess.run(
            ["scutil", "--proxy"],
            capture_output=True,
            text=True,
            timeout=3,
            check=False,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return None

    for enable_key, host_key, port_key in (
        ("HTTPSEnable", "HTTPSProxy", "HTTPSPort"),
        ("HTTPEnable", "HTTPProxy", "HTTPPort"),
    ):
        if _scutil_proxy_value(output, enable_key) == "1":
            host = _scutil_proxy_value(output, host_key)
            port = _scutil_proxy_value(output, port_key)
            if host and port:
                return f"http://{host}:{port}"
    return None


def probe(url: str, proxy: str = "auto", timeout: float = 10.0) -> dict[str, Any]:
    """Fetch a URL with certificate verification enabled.

    An HTTP error response (401/403/404/421/...) still proves reachability and
    is reported as a status rather than an error.
    """

    proxy_url: str | None
    mode = (proxy or "auto").lower()
    if mode == "none":
        proxy_url = None
    elif mode == "auto":
        proxy_url = detect_system_proxy()
    else:
        proxy_url = proxy

    handlers: list[urllib.request.BaseHandler] = []
    if proxy_url:
        handlers.append(urllib.request.ProxyHandler({"http": proxy_url, "https": proxy_url}))
    else:
        handlers.append(urllib.request.ProxyHandler({}))
    context = ssl.create_default_context()
    handlers.append(urllib.request.HTTPSHandler(context=context))
    opener = urllib.request.build_opener(*handlers)

    request = urllib.request.Request(
        url,
        headers={"User-Agent": "agent-router-mvp-probe/0.1"},
        method="GET",
    )
    started = time.monotonic()
    try:
        with opener.open(request, timeout=timeout) as response:
            response.read(1024)
            status = response.status
            error = None
    except urllib.error.HTTPError as exc:
        status = exc.code
        error = None
    except (urllib.error.URLError, ssl.SSLError, TimeoutError, OSError) as exc:
        status = None
        error = f"{type(exc).__name__}: {exc}"
    elapsed_ms = round((time.monotonic() - started) * 1000, 3)
    return {
        "url": url,
        "proxy": proxy_url or "direct",
        "status": status,
        "reachable": status is not None,
        "elapsed_ms": elapsed_ms,
        "error": error,
    }
