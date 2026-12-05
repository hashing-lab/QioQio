#!/usr/bin/env python3
"""Test launcher for an unknown OpenAI-compatible agent.

It intentionally uses only the standard library and the proxy/CA environment
provided by AgentLaunchManager.  It is not in any preset agent allowlist.
"""

from __future__ import annotations

import argparse
import json
import ssl
import sys
import urllib.request


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", default="https://api.openai.com/v1/chat/completions")
    parser.add_argument("--prompt", default="Reply with exactly: AGENT_ROUTER_LAUNCH_OK")
    parser.add_argument("--marker", default="AGENT_ROUTER_LAUNCH_OK")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    payload = json.dumps(
        {
            "model": "gpt-4o-mini",
            "stream": False,
            "messages": [{"role": "user", "content": args.prompt}],
        }
    ).encode()
    request = urllib.request.Request(
        args.url,
        data=payload,
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer launch-test-dummy",
            "User-Agent": "agent-router-unknown-agent/1",
        },
    )
    context = ssl.create_default_context()
    try:
        with urllib.request.urlopen(request, timeout=args.timeout, context=context) as response:
            data = response.read().decode("utf-8", "replace")
    except Exception as exc:  # noqa: BLE001
        print(f"ERROR {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1
    print(data)
    return 0 if args.marker in data else 2


if __name__ == "__main__":
    raise SystemExit(main())
