#!/usr/bin/env python3
"""Standalone stdlib unittest suite for tests/fixtures/mock_acp_agent.py."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any


FIXTURE_DIR = Path(__file__).resolve().parent
MOCK_ACP_PATH = FIXTURE_DIR / "mock_acp_agent.py"

MOCK_BB_MCP_SCRIPT = r'''#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

STORE = Path(os.environ["QIOQIO_BLACKBOARD_PATH"])

def load_state():
    if STORE.exists():
        return json.loads(STORE.read_text(encoding="utf-8"))
    return {"entries": {}, "intents": {}, "mcp_log": []}

def save_state(state):
    STORE.parent.mkdir(parents=True, exist_ok=True)
    STORE.write_text(json.dumps(state, indent=2), encoding="utf-8")

def send(obj):
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    state = load_state()

    if method == "initialize":
        pv = params.get("protocolVersion")
        state["mcp_log"].append({"event": "initialize", "protocolVersion": pv})
        save_state(state)
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {"listChanged": False}},
                "serverInfo": {"name": "mock-bb-mcp", "version": "0.1.0"},
            },
        })
    elif method == "notifications/initialized":
        state["mcp_log"].append({"event": "notifications/initialized"})
        save_state(state)
    elif method == "tools/list":
        state["mcp_log"].append({"event": "tools/list"})
        save_state(state)
        tools = [
            {"name": n, "description": n, "inputSchema": {"type": "object"}}
            for n in ["read", "write", "claim_intent", "release_intent", "list"]
        ]
        send({"jsonrpc": "2.0", "id": req_id, "result": {"tools": tools}})
    elif method == "tools/call":
        name = params.get("name")
        args = params.get("arguments") or {}
        state["mcp_log"].append({"event": "tools/call", "name": name, "args": args})
        if name == "claim_intent":
            key = args["key"]
            owner = args["owner"]
            existing = state["intents"].get(key)
            if existing and existing["owner"] != owner:
                save_state(state)
                payload = {"claimed": False, "owner": existing["owner"]}
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(payload)}],
                        "structuredContent": payload,
                        "isError": False,
                    },
                })
            else:
                state["intents"][key] = {"key": key, "owner": owner, "lease_secs": args.get("lease_secs", 60)}
                save_state(state)
                payload = {"claimed": True, "owner": owner}
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(payload)}],
                        "structuredContent": payload,
                        "isError": False,
                    },
                })
        elif name == "read":
            entry = state["entries"].get(args["key"])
            save_state(state)
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(entry)}],
                    "structuredContent": {"entry": entry},
                },
            })
        elif name == "write":
            key = args["key"]
            prev = state["entries"].get(key)
            ver = (prev["version"] + 1) if prev else 1
            entry = {
                "key": key,
                "layer": args.get("layer", "working"),
                "kind": args.get("kind", "finding"),
                "value": args.get("value"),
                "author": args.get("author", os.environ.get("QIOQIO_AGENT_ID", "unknown")),
                "version": ver,
            }
            state["entries"][key] = entry
            save_state(state)
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(entry)}],
                    "structuredContent": entry,
                },
            })
        elif name == "release_intent":
            key = args["key"]
            owner = args["owner"]
            existing = state["intents"].get(key)
            released = bool(existing and existing["owner"] == owner)
            if released:
                del state["intents"][key]
            save_state(state)
            payload = {"released": released}
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(payload)}],
                    "structuredContent": payload,
                },
            })
        elif name == "list":
            save_state(state)
            entries = list(state["entries"].values())
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": json.dumps(entries)}],
                    "structuredContent": {"entries": entries},
                },
            })
'''

MOCK_CLI_SHIM_SCRIPT = r'''#!/usr/bin/env python3
import argparse
import json
import sys
from pathlib import Path

def load_store(path: Path):
    if path.exists():
        return json.loads(path.read_text(encoding="utf-8"))
    return {"entries": {}, "intents": {}, "cli_log": []}

def save_store(path: Path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2), encoding="utf-8")

def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd")
    bb = sub.add_parser("bb")
    bb.add_argument("op", choices=["read", "write", "claim", "release", "list"])
    bb.add_argument("--store", required=True)
    bb.add_argument("--backend", default="jsonl")
    bb.add_argument("--key")
    bb.add_argument("--layer", default="working")
    bb.add_argument("--kind", default="finding")
    bb.add_argument("--value")
    bb.add_argument("--author", default="cli")
    bb.add_argument("--owner", default="cli")
    bb.add_argument("--lease-secs", type=int, default=60)
    bb.add_argument("--json", action="store_true")
    args = parser.parse_args()

    store_path = Path(args.store)
    data = load_store(store_path)
    data.setdefault("cli_log", []).append({"op": args.op, "key": args.key})

    if args.op == "claim":
        existing = data["intents"].get(args.key)
        if existing and existing["owner"] != args.owner:
            save_store(store_path, data)
            print(json.dumps({"claimed": False, "owner": existing["owner"]}))
            return 0
        data["intents"][args.key] = {"key": args.key, "owner": args.owner, "lease_secs": args.lease_secs}
        save_store(store_path, data)
        print(json.dumps({"claimed": True, "owner": args.owner}))
    elif args.op == "read":
        save_store(store_path, data)
        print(json.dumps({"entry": data["entries"].get(args.key)}))
    elif args.op == "write":
        prev = data["entries"].get(args.key)
        ver = (prev["version"] + 1) if prev else 1
        entry = {
            "key": args.key,
            "layer": args.layer,
            "kind": args.kind,
            "value": args.value,
            "author": args.author,
            "version": ver,
        }
        data["entries"][args.key] = entry
        save_store(store_path, data)
        print(json.dumps(entry))
    elif args.op == "release":
        existing = data["intents"].get(args.key)
        released = bool(existing and existing["owner"] == args.owner)
        if released:
            del data["intents"][args.key]
        save_store(store_path, data)
        print(json.dumps({"released": released}))
    elif args.op == "list":
        save_store(store_path, data)
        print(json.dumps({"entries": list(data["entries"].values())}))
    return 0

if __name__ == "__main__":
    sys.exit(main())
'''


class AcpHarness:
    def __init__(self, mode: str = "echo", env: dict[str, str] | None = None) -> None:
        cmd = [sys.executable, str(MOCK_ACP_PATH), "--mode", mode]
        merged_env = dict(os.environ)
        if env:
            merged_env.update(env)
        self.proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=merged_env,
        )
        self._next_id = 1

    def send_raw(self, text: str) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write((text + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def send_json(self, obj: Any) -> None:
        self.send_raw(json.dumps(obj, separators=(",", ":")))

    def read_line_json(self) -> dict[str, Any]:
        assert self.proc.stdout is not None
        raw = self.proc.stdout.readline()
        if not raw:
            stderr = self.proc.stderr.read().decode("utf-8", errors="replace") if self.proc.stderr else ""
            raise AssertionError(f"Unexpected EOF from mock_acp_agent.py; stderr={stderr!r}")
        return json.loads(raw.decode("utf-8"))

    def request(self, method: str, params: dict[str, Any] | None = None) -> tuple[dict[str, Any], list[dict[str, Any]]]:
        req_id = self._next_id
        self._next_id += 1
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        self.send_json(payload)
        updates: list[dict[str, Any]] = []
        while True:
            msg = self.read_line_json()
            if msg.get("id") == req_id:
                return msg, updates
            updates.append(msg)

    def send_request_only(self, method: str, params: dict[str, Any] | None = None) -> int:
        req_id = self._next_id
        self._next_id += 1
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        self.send_json(payload)
        return req_id

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        payload: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        self.send_json(payload)

    def close_and_wait(self) -> tuple[int, float, str]:
        t0 = time.monotonic()
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        rc = self.proc.wait(timeout=1.5)
        elapsed = time.monotonic() - t0
        stderr = self.proc.stderr.read().decode("utf-8", errors="replace") if self.proc.stderr else ""
        if self.proc.stdout:
            self.proc.stdout.close()
        if self.proc.stderr:
            self.proc.stderr.close()
        return rc, elapsed, stderr


class TestMockAcpAgent(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bb_path = self.root / "blackboard.json"
        self.bb_mcp_path = self.root / "mock_bb_mcp.py"
        self.bb_mcp_path.write_text(MOCK_BB_MCP_SCRIPT, encoding="utf-8")
        self.bb_mcp_path.chmod(self.bb_mcp_path.stat().st_mode | stat.S_IXUSR)

        self.cli_bin_dir = self.root / "bin"
        self.cli_bin_dir.mkdir(parents=True, exist_ok=True)
        self.cli_shim = self.cli_bin_dir / "qioqio-harness"
        self.cli_shim.write_text(MOCK_CLI_SHIM_SCRIPT, encoding="utf-8")
        self.cli_shim.chmod(self.cli_shim.stat().st_mode | stat.S_IXUSR)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _init_and_new_session(
        self, h: AcpHarness, mcp_servers: list[dict[str, Any]] | None = None
    ) -> str:
        resp, _ = h.request(
            "initialize",
            {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "test", "version": "1.0"}},
        )
        self.assertIn("result", resp)
        self.assertEqual(resp["result"]["protocolVersion"], 1)
        self.assertIsInstance(resp["result"]["protocolVersion"], int)

        sess_resp, _ = h.request(
            "session/new",
            {"cwd": str(self.root), "mcpServers": mcp_servers or []},
        )
        self.assertIn("result", sess_resp)
        return sess_resp["result"]["sessionId"]

    def test_echo_mode_and_clean_eof_shutdown(self) -> None:
        h = AcpHarness(mode="echo")
        sid = self._init_and_new_session(h)
        resp, updates = h.request(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "hello acp"}]},
        )
        self.assertEqual(resp["result"]["stopReason"], "end_turn")
        kinds = [u["params"]["update"]["sessionUpdate"] for u in updates]
        self.assertIn("agent_thought_chunk", kinds)
        self.assertIn("agent_message_chunk", kinds)
        msg_texts = [
            u["params"]["update"]["content"]["text"]
            for u in updates
            if u["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        ]
        self.assertTrue(any("hello acp" in t for t in msg_texts))

        rc, elapsed, _ = h.close_and_wait()
        self.assertEqual(rc, 0)
        self.assertLess(elapsed, 1.0)

    def test_bb_mcp_untagged_stdio_and_typed_stdio(self) -> None:
        self.bb_path.write_text(
            json.dumps(
                {
                    "entries": {
                        "planner/task-1": {
                            "key": "planner/task-1",
                            "layer": "core",
                            "kind": "fact",
                            "value": "inspect module X",
                            "author": "planner",
                            "version": 1,
                        }
                    },
                    "intents": {},
                    "mcp_log": [],
                }
            ),
            encoding="utf-8",
        )
        for server_entry in [
            # Untagged McpServer::Stdio (exact shape emitted by agent-client-protocol)
            {
                "name": "blackboard",
                "command": sys.executable,
                "args": [str(self.bb_mcp_path)],
                "env": [
                    {"name": "QIOQIO_BLACKBOARD_PATH", "value": str(self.bb_path)},
                    {"name": "QIOQIO_SESSION_ID", "value": "sess-untagged"},
                    {"name": "QIOQIO_AGENT_ID", "value": "acp-worker-1"},
                ],
            },
            # Explicit "type": "stdio"
            {
                "type": "stdio",
                "name": "blackboard",
                "command": sys.executable,
                "args": [str(self.bb_mcp_path)],
                "env": [
                    {"name": "QIOQIO_BLACKBOARD_PATH", "value": str(self.bb_path)},
                    {"name": "QIOQIO_SESSION_ID", "value": "sess-typed"},
                    {"name": "QIOQIO_AGENT_ID", "value": "acp-worker-2"},
                ],
            },
        ]:
            h = AcpHarness(mode="bb_mcp")
            sid = self._init_and_new_session(h, mcp_servers=[server_entry])
            resp, updates = h.request(
                "session/prompt",
                {
                    "sessionId": sid,
                    "prompt": [{"type": "text", "text": "collaborate [read_key:planner/task-1]"}],
                },
            )
            self.assertEqual(resp["result"]["stopReason"], "end_turn")
            update_types = {u["params"]["update"]["sessionUpdate"] for u in updates}
            self.assertTrue(
                {"agent_thought_chunk", "tool_call", "tool_call_update", "agent_message_chunk"}.issubset(
                    update_types
                )
            )
            rc, elapsed, _ = h.close_and_wait()
            self.assertEqual(rc, 0)
            self.assertLess(elapsed, 1.0)

        state = json.loads(self.bb_path.read_text(encoding="utf-8"))
        init_events = [e for e in state["mcp_log"] if e["event"] == "initialize"]
        self.assertEqual(len(init_events), 2)
        self.assertTrue(all(e["protocolVersion"] == "2025-11-25" for e in init_events))
        self.assertTrue(any(e["event"] == "notifications/initialized" for e in state["mcp_log"]))
        self.assertIn("worker/finding-1", state["entries"])
        self.assertEqual(state["entries"]["worker/finding-1"]["layer"], "working")
        self.assertEqual(state["entries"]["worker/finding-1"]["kind"], "finding")
        self.assertEqual(state["intents"], {})

    def test_cli_bb_fallback_mode(self) -> None:
        self.bb_path.write_text(
            json.dumps(
                {
                    "entries": {
                        "planner/task-1": {
                            "key": "planner/task-1",
                            "layer": "core",
                            "kind": "fact",
                            "value": "fallback task",
                            "author": "planner",
                            "version": 1,
                        }
                    },
                    "intents": {},
                }
            ),
            encoding="utf-8",
        )
        h = AcpHarness(
            mode="cli_bb_fallback",
            env={
                "QIOQIO_BLACKBOARD_PATH": str(self.bb_path),
                "QIOQIO_AGENT_ID": "cli-worker-1",
                "QIOQIO_HARNESS_BIN": str(self.cli_shim),
            },
        )
        sid = self._init_and_new_session(h)
        resp, updates = h.request(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "run cli fallback"}]},
        )
        self.assertEqual(resp["result"]["stopReason"], "end_turn")
        self.assertTrue(any(u["params"]["update"]["sessionUpdate"] == "tool_call" for u in updates))
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

        state = json.loads(self.bb_path.read_text(encoding="utf-8"))
        ops = [c["op"] for c in state["cli_log"]]
        self.assertEqual(ops, ["claim", "read", "write", "release"])
        self.assertIn("worker/cli-finding-1", state["entries"])
        self.assertEqual(state["intents"], {})

    def test_bb_conflict_mode_reports_blocked(self) -> None:
        self.bb_path.write_text(
            json.dumps(
                {
                    "entries": {},
                    "intents": {
                        "shared/contested-key": {
                            "key": "shared/contested-key",
                            "owner": "planner",
                            "lease_secs": 120,
                        }
                    },
                    "mcp_log": [],
                }
            ),
            encoding="utf-8",
        )
        h = AcpHarness(mode="bb_conflict")
        sid = self._init_and_new_session(
            h,
            mcp_servers=[
                {
                    "name": "blackboard",
                    "command": sys.executable,
                    "args": [str(self.bb_mcp_path)],
                    "env": [
                        {"name": "QIOQIO_BLACKBOARD_PATH", "value": str(self.bb_path)},
                        {"name": "QIOQIO_AGENT_ID", "value": "worker-2"},
                    ],
                }
            ],
        )
        resp, updates = h.request(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "[key:shared/contested-key]"}]},
        )
        self.assertEqual(resp["result"]["stopReason"], "end_turn")
        msg_json = json.loads(
            [
                u["params"]["update"]["content"]["text"]
                for u in updates
                if u["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            ][-1]
        )
        self.assertFalse(msg_json["claimed"])
        self.assertEqual(msg_json["status"], "conflict_blocked")
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_file_mutation_mode(self) -> None:
        h = AcpHarness(mode="file_mutation")
        sid = self._init_and_new_session(h)
        resp, _ = h.request(
            "session/prompt",
            {
                "sessionId": sid,
                "prompt": [{"type": "text", "text": "[file:sub/hello.txt][content:hi-sandbox]"}],
            },
        )
        self.assertEqual(resp["result"]["stopReason"], "end_turn")
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)
        self.assertEqual((self.root / "sub/hello.txt").read_text(encoding="utf-8"), "hi-sandbox")

    def test_auth_required_mode(self) -> None:
        h = AcpHarness(mode="auth_required")
        init_resp, _ = h.request(
            "initialize", {"protocolVersion": 1, "clientCapabilities": {}}
        )
        self.assertTrue(len(init_resp["result"]["authMethods"]) >= 1)
        method_id = init_resp["result"]["authMethods"][0]["id"]

        unauth_resp, _ = h.request("session/new", {"cwd": str(self.root), "mcpServers": []})
        self.assertEqual(unauth_resp["error"]["code"], -32000)

        auth_resp, _ = h.request("authenticate", {"methodId": method_id})
        self.assertEqual(auth_resp["result"], {})

        sess_resp, _ = h.request("session/new", {"cwd": str(self.root), "mcpServers": []})
        self.assertIn("sessionId", sess_resp["result"])
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_permission_mode(self) -> None:
        h = AcpHarness(mode="permission")
        sid = self._init_and_new_session(h)
        prompt_id = h.send_request_only(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "need permission"}]},
        )
        perm_req = None
        while True:
            msg = h.read_line_json()
            if msg.get("method") == "session/request_permission":
                perm_req = msg
                break
        assert perm_req is not None
        h.send_json(
            {
                "jsonrpc": "2.0",
                "id": perm_req["id"],
                "result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}},
            }
        )
        final_resp = None
        while True:
            msg = h.read_line_json()
            if msg.get("id") == prompt_id:
                final_resp = msg
                break
        assert final_resp is not None
        self.assertEqual(final_resp["result"]["stopReason"], "end_turn")
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_cancel_slow_mode(self) -> None:
        h = AcpHarness(mode="cancel_slow")
        sid = self._init_and_new_session(h)
        prompt_id = h.send_request_only(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "[wait_secs:5.0]"}]},
        )
        time.sleep(0.08)
        h.notify("session/cancel", {"sessionId": sid})
        final_resp = None
        while True:
            msg = h.read_line_json()
            if msg.get("id") == prompt_id:
                final_resp = msg
                break
        assert final_resp is not None
        self.assertEqual(final_resp["result"]["stopReason"], "cancelled")
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_error_mode_returns_jsonrpc_error(self) -> None:
        h = AcpHarness(mode="error")
        sid = self._init_and_new_session(h)
        resp, _ = h.request(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "fail"}]},
        )
        self.assertIn("error", resp)
        self.assertEqual(resp["error"]["code"], -32603)
        self.assertNotIn("result", resp)
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_env_echo_mode(self) -> None:
        h = AcpHarness(
            mode="env_echo",
            env={
                "QIOQIO_BLACKBOARD_PATH": "/tmp/bb-test.jsonl",
                "QIOQIO_SESSION_ID": "sess-xyz",
                "QIOQIO_AGENT_ID": "agent-42",
            },
        )
        sid = self._init_and_new_session(h)
        resp, updates = h.request(
            "session/prompt",
            {"sessionId": sid, "prompt": [{"type": "text", "text": "echo env"}]},
        )
        self.assertEqual(resp["result"]["stopReason"], "end_turn")
        msg_json = json.loads(
            [
                u["params"]["update"]["content"]["text"]
                for u in updates
                if u["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            ][-1]
        )
        self.assertEqual(msg_json["QIOQIO_BLACKBOARD_PATH"], "/tmp/bb-test.jsonl")
        self.assertEqual(msg_json["QIOQIO_SESSION_ID"], "sess-xyz")
        self.assertEqual(msg_json["QIOQIO_AGENT_ID"], "agent-42")
        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_session_echo_mode_counts_prompts_per_session(self) -> None:
        h = AcpHarness(mode="session_echo")

        def init() -> None:
            resp, _ = h.request(
                "initialize",
                {"protocolVersion": 1, "clientCapabilities": {}, "clientInfo": {"name": "test", "version": "1.0"}},
            )
            self.assertIn("result", resp)

        def new_session() -> str:
            sess_resp, _ = h.request(
                "session/new",
                {"cwd": str(self.root), "mcpServers": []},
            )
            self.assertIn("result", sess_resp)
            return sess_resp["result"]["sessionId"]

        def prompt(sid: str, text: str) -> dict[str, Any]:
            resp, updates = h.request(
                "session/prompt",
                {"sessionId": sid, "prompt": [{"type": "text", "text": text}]},
            )
            self.assertEqual(resp["result"]["stopReason"], "end_turn")
            return json.loads(
                [
                    u["params"]["update"]["content"]["text"]
                    for u in updates
                    if u["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                ][-1]
            )

        init()
        sid = new_session()

        first = prompt(sid, "turn one")
        self.assertEqual(first["mode"], "session_echo")
        self.assertEqual(first["sessionId"], sid)
        self.assertEqual(first["sessionPrompts"], 1)
        self.assertEqual(first["totalSessions"], 1)

        # Same live session: the per-session counter must keep climbing while
        # the total session count stays flat (no cold-start in between).
        second = prompt(sid, "turn two")
        self.assertEqual(second["sessionId"], sid)
        self.assertEqual(second["sessionPrompts"], 2)
        self.assertEqual(second["totalSessions"], 1)

        # A brand-new session on the same subprocess bumps both counters.
        sid2 = new_session()
        self.assertNotEqual(sid2, sid)
        third = prompt(sid2, "turn three on new session")
        self.assertEqual(third["sessionId"], sid2)
        self.assertEqual(third["sessionPrompts"], 1)
        self.assertEqual(third["totalSessions"], 2)

        rc, _, _ = h.close_and_wait()
        self.assertEqual(rc, 0)

    def test_protocol_rejects_batch_and_string_version(self) -> None:
        h = AcpHarness(mode="echo")
        h.send_json([{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}])
        batch_err = h.read_line_json()
        self.assertEqual(batch_err["error"]["code"], -32600)

        bad_ver_resp, _ = h.request("initialize", {"protocolVersion": "1.0.0", "clientCapabilities": {}})
        self.assertEqual(bad_ver_resp["error"]["code"], -32602)
        rc, elapsed, _ = h.close_and_wait()
        self.assertEqual(rc, 0)
        self.assertLess(elapsed, 1.0)

    def test_permission_mode_directives_and_multi_case(self) -> None:
        import base64
        import sys

        sys.path.insert(0, str(FIXTURE_DIR))
        import mock_acp_agent  # noqa: E402

        # 1. Bracket-balanced parse_directives preserves nested JSON arrays and strings
        prompt_nested = (
            '[perm_locations:["src/a].rs","src/b.rs"]] '
            '[perm_input_json:{"path":"src/a].rs","arr":[1,2]}] '
            '[perm_cases:[{"id":"c1","title":"read","locations":["src/lib.rs"]}]]'
        )
        parsed = mock_acp_agent.parse_directives(prompt_nested)
        self.assertEqual(json.loads(parsed["perm_locations"]), ["src/a].rs", "src/b.rs"])
        self.assertEqual(json.loads(parsed["perm_input_json"])["arr"], [1, 2])
        self.assertEqual(json.loads(parsed["perm_cases"])[0]["locations"], ["src/lib.rs"])

        # 2. Single-case directive sets toolCall fields accurately
        h1 = AcpHarness(mode="permission")
        sid1 = self._init_and_new_session(h1)
        prompt_id1 = h1.send_request_only(
            "session/prompt",
            {
                "sessionId": sid1,
                "prompt": [
                    {
                        "type": "text",
                        "text": (
                            '[perm_id:tc-single] [perm_title:write out.txt] '
                            '[perm_name:write_file] [perm_kind:edit] '
                            '[perm_locations:["out.txt"]] '
                            '[perm_input_json:{"path":"out.txt"}]'
                        ),
                    }
                ],
            },
        )
        perm_req = None
        while True:
            msg = h1.read_line_json()
            if msg.get("method") == "session/request_permission":
                perm_req = msg
                break
        assert perm_req is not None
        tc = perm_req["params"]["toolCall"]
        self.assertEqual(tc["toolCallId"], "tc-single")
        self.assertEqual(tc["title"], "write out.txt")
        self.assertEqual(tc["name"], "write_file")
        self.assertEqual(tc["kind"], "edit")
        self.assertEqual(tc["locations"], [{"path": "out.txt"}])
        self.assertEqual(tc["rawInput"], {"path": "out.txt"})
        h1.send_json(
            {
                "jsonrpc": "2.0",
                "id": perm_req["id"],
                "result": {"outcome": {"outcome": "selected", "optionId": "reject-once"}},
            }
        )
        final1 = None
        while True:
            msg = h1.read_line_json()
            if msg.get("id") == prompt_id1:
                final1 = msg
                break
        assert final1 is not None
        self.assertEqual(final1["result"]["stopReason"], "end_turn")
        rc1, _, _ = h1.close_and_wait()
        self.assertEqual(rc1, 0)

        # 3. Multi-case perm_cases & perm_cases_b64 emit results array
        cases_payload = [
            {"id": "k1", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read"},
            {"id": "k2", "title": "write_file out.txt", "name": "write_file", "kind": "edit"},
        ]
        b64 = base64.b64encode(json.dumps(cases_payload).encode("utf-8")).decode("ascii")
        h2 = AcpHarness(mode="permission")
        sid2 = self._init_and_new_session(h2)
        prompt_id2 = h2.send_request_only(
            "session/prompt",
            {"sessionId": sid2, "prompt": [{"type": "text", "text": f"[perm_cases_b64:{b64}]"}]},
        )
        updates2: list[dict[str, Any]] = []
        seen_ids: list[str] = []
        final2 = None
        while True:
            msg = h2.read_line_json()
            if msg.get("method") == "session/request_permission":
                seen_ids.append(msg["params"]["toolCall"]["toolCallId"])
                opt = "allow-once" if len(seen_ids) == 1 else "reject-once"
                h2.send_json(
                    {
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {"outcome": {"outcome": "selected", "optionId": opt}},
                    }
                )
            elif msg.get("method") == "session/update":
                updates2.append(msg)
            elif msg.get("id") == prompt_id2:
                final2 = msg
                break
        assert final2 is not None
        self.assertEqual(seen_ids, ["k1", "k2"])
        self.assertEqual(final2["result"]["stopReason"], "end_turn")
        msg_text = [
            u["params"]["update"]["content"]["text"]
            for u in updates2
            if u["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        ][-1]
        results = json.loads(msg_text)["results"]
        self.assertEqual(
            [(r["id"], r["optionId"]) for r in results],
            [("k1", "allow-once"), ("k2", "reject-once")],
        )
        rc2, _, _ = h2.close_and_wait()
        self.assertEqual(rc2, 0)


if __name__ == "__main__":
    unittest.main()
