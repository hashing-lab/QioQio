#!/usr/bin/env python3
"""CLI for verifying direct / Clash-proxied egress from the gateway process."""

from __future__ import annotations

import argparse
import json

from gateway.upstream import probe

DEFAULT_URLS = (
    "https://api.anthropic.com/",
    "https://api.openai.com/",
)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Probe LLM provider reachability")
    parser.add_argument("--url", action="append", default=[], help="URL to probe (repeatable)")
    parser.add_argument("--proxy", default="auto", help="auto | none | http://host:port")
    parser.add_argument("--timeout", type=float, default=10.0)
    args = parser.parse_args(argv)

    urls = args.url or list(DEFAULT_URLS)
    results = [probe(url, proxy=args.proxy, timeout=args.timeout) for url in urls]
    print(json.dumps({"results": results}, indent=2, ensure_ascii=False))
    return 0 if all(item["reachable"] for item in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
