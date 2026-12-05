#!/usr/bin/env python3
"""Run Claude Code with an isolated home and test-only credentials.

This is deliberately isolated from ~/.claude so an existing OAuth token,
CC Switch base URL, hooks, or settings can never be used by the test.  The
agent talks to the official endpoint (or the local explicit proxy) with a
dummy API key.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True)
    parser.add_argument("--ca", required=True)
    parser.add_argument("--mode", choices=("local", "proxy"), default="local")
    parser.add_argument("--proxy-url", default="http://127.0.0.1:8080")
    parser.add_argument("--prompt", choices=("text", "tool"), default="text")
    args = parser.parse_args()

    home = tempfile.mkdtemp(prefix="agent-router-claude-")
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
        "HOME": home,
        "TMPDIR": home,
        "LANG": os.environ.get("LANG", "en_US.UTF-8"),
        "TERM": "dumb",
        "CLAUDE_CONFIG_DIR": home,
        "ANTHROPIC_API_KEY": "sk-ant-api03-agent-router-dummy",
        "ANTHROPIC_BASE_URL": "https://api.anthropic.com",
        "NODE_EXTRA_CA_CERTS": args.ca,
        "SSL_CERT_FILE": args.ca,
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "DISABLE_AUTOUPDATER": "1",
        "DISABLE_TELEMETRY": "1",
        "DISABLE_ERROR_REPORTING": "1",
    }
    if args.mode == "proxy":
        env.update(
            {
                "HTTPS_PROXY": args.proxy_url,
                "HTTP_PROXY": args.proxy_url,
                "NO_PROXY": "localhost,127.0.0.1",
            }
        )

    if args.prompt == "tool":
        prompt = (
            "Use the Bash tool to run echo AGENT_ROUTER_TOOL_OK, "
            "then reply with exactly: AGENT_ROUTER_TOOL_DONE"
        )
        cmd = [
            "claude",
            "--bare",
            "--no-session-persistence",
            "-p",
            "--output-format",
            "text",
            "--max-turns",
            "3",
            "--dangerously-skip-permissions",
            "--allowedTools",
            "Bash",
            "--model",
            "sonnet",
            prompt,
        ]
    else:
        prompt = "Reply with exactly: AGENT_ROUTER_AGENT_OK"
        cmd = [
            "claude",
            "--bare",
            "--no-session-persistence",
            "-p",
            "--output-format",
            "text",
            "--max-turns",
            "1",
            "--model",
            "sonnet",
            prompt,
        ]

    print("CMD " + " ".join(cmd), flush=True)
    try:
        completed = subprocess.run(
            cmd,
            cwd=args.root,
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        print("EXIT", completed.returncode, flush=True)
        print(completed.stdout, end="", flush=True)
        if completed.stderr:
            print("STDERR:", file=sys.stderr, flush=True)
            print(completed.stderr, file=sys.stderr, flush=True)
        return completed.returncode
    except subprocess.TimeoutExpired as exc:
        print("TIMEOUT", flush=True)
        if exc.stdout:
            print(exc.stdout.decode("utf-8", "replace"), flush=True)
        if exc.stderr:
            print(exc.stderr.decode("utf-8", "replace"), file=sys.stderr, flush=True)
        return 124
    finally:
        shutil.rmtree(home, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
