#!/usr/bin/env python3
"""Run Codex with an isolated CODEX_HOME and a dummy API key.

The test intentionally does not read ~/.codex/auth.json or user config.

Codex 0.171.0 prefers the native Responses WebSocket transport when the
provider supports it.  The gateway implements that transport; this runner does
not set HTTPS_PROXY in local mode, so a local capture successful run proves the
WebSocket path rather than the explicit-proxy fallback.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile

DUMMY_KEY = "sk-proj-agentrouter000000000000000000000000000000000000000000"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True)
    parser.add_argument("--ca", required=True)
    parser.add_argument("--mode", choices=("local", "proxy"), default="proxy")
    parser.add_argument("--proxy-url", default="http://127.0.0.1:8080")
    parser.add_argument("--prompt", choices=("text", "tool"), default="text")
    args = parser.parse_args()

    home = tempfile.mkdtemp(prefix="agent-router-codex-")
    with open(os.path.join(home, "auth.json"), "w", encoding="utf-8") as handle:
        json.dump(
            {
                "OPENAI_API_KEY": DUMMY_KEY,
                "tokens": None,
                "last_refresh": None,
            },
            handle,
        )

    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
        "HOME": home,
        "TMPDIR": home,
        "LANG": os.environ.get("LANG", "en_US.UTF-8"),
        "TERM": "dumb",
        "CODEX_HOME": home,
        "OPENAI_BASE_URL": "https://api.openai.com/v1",
        "SSL_CERT_FILE": args.ca,
        "SSL_CERT_DIR": os.path.dirname(args.ca),
        "CODEX_CA_CERTIFICATE": args.ca,
        "RUST_LOG": "warn",
    }
    if args.mode == "proxy":
        env.update(
            {
                "HTTPS_PROXY": args.proxy_url,
                "HTTP_PROXY": args.proxy_url,
                "NO_PROXY": "localhost,127.0.0.1",
            }
        )

    last_message = os.path.join(home, "last.txt")
    if args.prompt == "tool":
        prompt = (
            "Use the exec_command tool to run the command it asks for, "
            "then reply with exactly: AGENT_ROUTER_WS_TOOL_DONE"
        )
        cmd = [
            "codex",
            "exec",
            "--ignore-user-config",
            "--ephemeral",
            "--skip-git-repo-check",
            "--dangerously-bypass-approvals-and-sandbox",
            "--model",
            "gpt-5",
            "--output-last-message",
            last_message,
            prompt,
        ]
    else:
        prompt = "Reply with exactly: AGENT_ROUTER_AGENT_OK"
        cmd = [
            "codex",
            "exec",
            "--ignore-user-config",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--model",
            "gpt-5",
            "--output-last-message",
            last_message,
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
            timeout=150,
        )
        print("EXIT", completed.returncode, flush=True)
        print(completed.stdout, end="", flush=True)
        if completed.stderr:
            print("STDERR:", file=sys.stderr, flush=True)
            print(completed.stderr, file=sys.stderr, flush=True)
        if os.path.exists(last_message):
            print("LAST_START", flush=True)
            print(open(last_message, encoding="utf-8").read(), end="", flush=True)
            print("LAST_END", flush=True)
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
