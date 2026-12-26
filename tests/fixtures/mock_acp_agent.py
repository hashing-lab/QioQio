#!/usr/bin/env python3
"""Offline Mock ACP v1 Agent subprocess for qioqio-harness E2E tests.

Speaks ACP v1 NDJSON-RPC 2.0 over stdin/stdout (no Content-Length headers,
no batch arrays). All diagnostics go strictly to stderr.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from typing import Any


MODE_DIRECTIVE_RE = re.compile(r"\[mode:([a-zA-Z0-9_-]+)\]")
DIRECTIVE_START_RE = re.compile(r"\[([a-zA-Z0-9_]+):")


def log_err(msg: str) -> None:
    sys.stderr.write(f"[mock_acp_agent] {msg}\n")
    sys.stderr.flush()


def parse_directives(prompt_text: str) -> dict[str, str]:
    directives: dict[str, str] = {}
    pos = 0
    n = len(prompt_text)
    while pos < n:
        match = DIRECTIVE_START_RE.search(prompt_text, pos)
        if match is None:
            break
        key = match.group(1)
        val_start = match.end()
        depth = 1
        in_string = False
        escape = False
        idx = val_start
        closed = False
        while idx < n:
            ch = prompt_text[idx]
            if in_string:
                if escape:
                    escape = False
                elif ch == "\\":
                    escape = True
                elif ch == '"':
                    in_string = False
            else:
                if ch == '"':
                    in_string = True
                elif ch == "[":
                    depth += 1
                elif ch == "]":
                    depth -= 1
                    if depth == 0:
                        directives[key] = prompt_text[val_start:idx]
                        pos = idx + 1
                        closed = True
                        break
            idx += 1
        if not closed:
            pos = val_start
    return directives


def extract_prompt_text(params: dict[str, Any]) -> str:
    prompt_items = params.get("prompt")
    if not isinstance(prompt_items, list):
        return ""
    parts: list[str] = []
    for item in prompt_items:
        if isinstance(item, dict) and item.get("type") == "text":
            text = item.get("text")
            if isinstance(text, str):
                parts.append(text)
    return "\n".join(parts)


def convert_mcp_env(raw_env: Any) -> dict[str, str]:
    merged = dict(os.environ)
    if isinstance(raw_env, list):
        for entry in raw_env:
            if isinstance(entry, dict):
                name = entry.get("name")
                value = entry.get("value")
                if isinstance(name, str) and isinstance(value, str):
                    merged[name] = value
    elif isinstance(raw_env, dict):
        for k, v in raw_env.items():
            if isinstance(k, str) and isinstance(v, str):
                merged[k] = v
    return merged


def resolve_tool_name(advertised_names: list[str], candidates: list[str]) -> str | None:
    for cand in candidates:
        if cand in advertised_names:
            return cand
    for cand in candidates:
        for name in advertised_names:
            if name.endswith(f"_{cand}") or name.endswith(f".{cand}") or name.endswith(f"/{cand}"):
                return name
    return None


class McpStdioClient:
    """Minimal NDJSON-RPC 2.0 MCP client speaking protocolVersion 2025-11-25."""

    def __init__(self, command: str, args: list[str], env: dict[str, str], cwd: str | None) -> None:
        self.command = command
        self.args = args
        self.env = env
        self.cwd = cwd
        self._proc: subprocess.Popen[bytes] | None = None
        self._next_id = 1

    def __enter__(self) -> McpStdioClient:
        self._proc = subprocess.Popen(
            [self.command, *self.args],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self.env,
            cwd=self.cwd or None,
        )
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    def close(self) -> int | None:
        proc = self._proc
        if proc is None:
            return None
        self._proc = None
        try:
            if proc.stdin is not None and not proc.stdin.closed:
                proc.stdin.close()
        except OSError:
            pass
        try:
            rc = proc.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            proc.terminate()
            try:
                rc = proc.wait(timeout=0.4)
            except subprocess.TimeoutExpired:
                proc.kill()
                rc = proc.wait(timeout=0.2)
        for stream in (proc.stdout, proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass
        return rc

    def _send_line(self, payload: dict[str, Any]) -> None:
        if self._proc is None or self._proc.stdin is None:
            raise RuntimeError("MCP process stdin is not open")
        line = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
        self._proc.stdin.write(line)
        self._proc.stdin.flush()

    def _read_response_for(self, expected_id: int) -> dict[str, Any]:
        if self._proc is None or self._proc.stdout is None:
            raise RuntimeError("MCP process stdout is not open")
        while True:
            raw = self._proc.stdout.readline()
            if not raw:
                stderr_tail = ""
                if self._proc.stderr is not None:
                    try:
                        stderr_tail = self._proc.stderr.read().decode("utf-8", errors="replace")
                    except OSError:
                        pass
                raise RuntimeError(
                    f"MCP server closed stdout unexpectedly before id={expected_id}; stderr={stderr_tail!r}"
                )
            text = raw.decode("utf-8", errors="replace").strip()
            if not text:
                continue
            msg = json.loads(text)
            if isinstance(msg, dict) and msg.get("id") == expected_id:
                return msg

    def request(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        req_id = self._next_id
        self._next_id += 1
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        self._send_line(payload)
        resp = self._read_response_for(req_id)
        if "error" in resp and resp["error"] is not None:
            raise RuntimeError(f"MCP error for {method}: {resp['error']}")
        result = resp.get("result")
        return result if isinstance(result, dict) else {}

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        payload: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        self._send_line(payload)

    def handshake_and_list_tools(self) -> list[str]:
        init_res = self.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "mock-acp-agent", "version": "0.1.0"},
            },
        )
        log_err(f"MCP initialized: protocolVersion={init_res.get('protocolVersion')}")
        self.notify("notifications/initialized")
        tools_res = self.request("tools/list", {})
        tools = tools_res.get("tools", [])
        names: list[str] = []
        if isinstance(tools, list):
            for t in tools:
                if isinstance(t, dict) and isinstance(t.get("name"), str):
                    names.append(t["name"])
        return names

    def call_tool(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        return self.request("tools/call", {"name": name, "arguments": arguments})


class MockAcpAgent:
    def __init__(
        self,
        default_mode: str,
        strict_batch: bool = True,
        advertise_config_options: bool = False,
    ) -> None:
        self.default_mode = default_mode
        self.strict_batch = strict_batch
        self.advertise_config_options = advertise_config_options
        self.write_lock = threading.Lock()
        self.state_lock = threading.Lock()
        self.initialized = False
        self.authenticated = default_mode != "auth_required"
        self.session_counter = 0
        self.sessions: dict[str, dict[str, Any]] = {}
        self.cancel_events: dict[str, threading.Event] = {}
        self.client_req_counter = 1000
        self.pending_client_responses: dict[int, tuple[threading.Event, dict[str, Any]]] = {}
        self.active_children: list[McpStdioClient] = []
        self.eof_event = threading.Event()
        self.prompt_threads: list[threading.Thread] = []

    def send_json(self, obj: dict[str, Any]) -> None:
        line = json.dumps(obj, separators=(",", ":")) + "\n"
        with self.write_lock:
            sys.stdout.write(line)
            sys.stdout.flush()

    def send_result(self, req_id: Any, result: dict[str, Any]) -> None:
        self.send_json({"jsonrpc": "2.0", "id": req_id, "result": result})

    def send_error(self, req_id: Any, code: int, message: str, data: Any = None) -> None:
        err: dict[str, Any] = {"code": code, "message": message}
        if data is not None:
            err["data"] = data
        self.send_json({"jsonrpc": "2.0", "id": req_id, "error": err})

    def send_session_update(self, session_id: str, update: dict[str, Any]) -> None:
        self.send_json(
            {
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionId": session_id, "update": update},
            }
        )

    def emit_thought(self, session_id: str, text: str) -> None:
        self.send_session_update(
            session_id,
            {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": text}},
        )

    def emit_message(self, session_id: str, text: str) -> None:
        self.send_session_update(
            session_id,
            {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}},
        )

    def emit_tool_call(
        self,
        session_id: str,
        tool_call_id: str,
        title: str,
        name: str,
        raw_input: Any,
        kind: str = "other",
    ) -> None:
        self.send_session_update(
            session_id,
            {
                "sessionUpdate": "tool_call",
                "toolCallId": tool_call_id,
                "title": title,
                "name": name,
                "kind": kind,
                "status": "in_progress",
                "rawInput": raw_input,
            },
        )

    def emit_tool_call_update(
        self,
        session_id: str,
        tool_call_id: str,
        status: str,
        raw_output: Any,
    ) -> None:
        self.send_session_update(
            session_id,
            {
                "sessionUpdate": "tool_call_update",
                "toolCallId": tool_call_id,
                "status": status,
                "rawOutput": raw_output,
            },
        )

    def send_client_request(
        self, method: str, params: dict[str, Any], cancel_ev: threading.Event, timeout_secs: float = 10.0
    ) -> tuple[str, dict[str, Any] | None]:
        with self.state_lock:
            self.client_req_counter += 1
            req_id = self.client_req_counter
            ev = threading.Event()
            holder: dict[str, Any] = {}
            self.pending_client_responses[req_id] = (ev, holder)
        self.send_json({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        deadline = time.monotonic() + timeout_secs
        while time.monotonic() < deadline:
            if cancel_ev.is_set() or self.eof_event.is_set():
                with self.state_lock:
                    self.pending_client_responses.pop(req_id, None)
                return ("cancelled", None)
            if ev.wait(timeout=0.02):
                return ("ok", holder)
        with self.state_lock:
            self.pending_client_responses.pop(req_id, None)
        return ("timeout", None)

    def handle_initialize(self, req_id: Any, params: dict[str, Any]) -> None:
        pv = params.get("protocolVersion")
        if not isinstance(pv, int) or isinstance(pv, bool) or pv != 1:
            self.send_error(req_id, -32602, "protocolVersion must be integer 1")
            return
        self.initialized = True
        auth_methods: list[dict[str, Any]] = []
        if self.default_mode == "auth_required":
            auth_methods = [
                {
                    "id": "mock-token",
                    "name": "Mock Token",
                    "description": "Offline mock ACP authentication",
                }
            ]
        self.send_result(
            req_id,
            {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": False,
                    "promptCapabilities": {},
                    "mcpCapabilities": {"stdio": True},
                },
                "authMethods": auth_methods,
                "agentInfo": {"name": "mock-acp-agent", "version": "0.1.0"},
            },
        )

    def handle_authenticate(self, req_id: Any, params: dict[str, Any]) -> None:
        method_id = params.get("methodId")
        if not isinstance(method_id, str) or not method_id.strip():
            self.send_error(req_id, -32602, "authenticate requires non-empty methodId")
            return
        if self.default_mode == "auth_required" and method_id != "mock-token":
            self.send_error(req_id, -32000, f"unknown auth methodId '{method_id}'")
            return
        self.authenticated = True
        self.send_result(req_id, {})

    def handle_session_new(self, req_id: Any, params: dict[str, Any]) -> None:
        if self.default_mode == "auth_required" and not self.authenticated:
            self.send_error(req_id, -32000, "Authentication required before session/new")
            return
        cwd = params.get("cwd")
        if cwd is not None and not isinstance(cwd, str):
            self.send_error(req_id, -32602, "cwd must be a string")
            return
        raw_servers = params.get("mcpServers", [])
        if not isinstance(raw_servers, list):
            self.send_error(req_id, -32602, "mcpServers must be an array")
            return

        stdio_servers: list[dict[str, Any]] = []
        for entry in raw_servers:
            if not isinstance(entry, dict):
                continue
            stype = entry.get("type")
            # AcpAgentAdapter serializes McpServer::Stdio with omitted "type" or "type": "stdio"
            if stype is None or stype == "stdio":
                cmd = entry.get("command")
                args = entry.get("args", [])
                if isinstance(cmd, str) and cmd:
                    stdio_servers.append(
                        {
                            "name": entry.get("name", "mcp"),
                            "command": cmd,
                            "args": [str(a) for a in args] if isinstance(args, list) else [],
                            "env": convert_mcp_env(entry.get("env")),
                        }
                    )

        with self.state_lock:
            self.session_counter += 1
            session_id = f"mock-session-{self.session_counter}"
            self.sessions[session_id] = {
                "cwd": cwd or os.getcwd(),
                "stdio_servers": stdio_servers,
                "raw_mcp_servers": raw_servers,
                "config_values": {"model": "gemini-4-neon", "thought_level": "high"},
            }
            self.cancel_events[session_id] = threading.Event()

        result: dict[str, Any] = {"sessionId": session_id}
        if self.advertise_config_options:
            result["configOptions"] = self._build_config_options(session_id)
        self.send_result(req_id, result)

    def _build_config_options(self, session_id: str) -> list[dict[str, Any]]:
        cfg = self.sessions.get(session_id, {}).get("config_values", {})
        return [
            {
                "type": "select",
                "id": "model",
                "name": "Model",
                "category": "model",
                "currentValue": cfg.get("model", "gemini-4-neon"),
                "options": [
                    {"value": "gemini-4-neon", "name": "Gemini Neon"},
                    {"value": "gemini-4-carbon", "name": "Gemini Carbon"},
                ],
            },
            {
                "type": "select",
                "id": "thought_level",
                "name": "Thinking",
                "category": "thought_level",
                "currentValue": cfg.get("thought_level", "high"),
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "medium", "name": "Medium"},
                    {"value": "high", "name": "High"},
                    {"value": "xhigh", "name": "Extra High"},
                ],
            },
        ]

    def handle_set_config_option(self, req_id: Any, params: dict[str, Any]) -> None:
        sid = params.get("sessionId")
        config_id = params.get("configId")
        value = params.get("value")
        with self.state_lock:
            session = self.sessions.get(sid) if isinstance(sid, str) else None
            if session is None or not isinstance(config_id, str) or not isinstance(value, str):
                self.send_error(req_id, -32602, "Invalid set_config_option params")
                return
            session.setdefault("config_values", {})[config_id] = value
            opts = self._build_config_options(sid)
        self.send_result(req_id, {"configOptions": opts})

    def _effective_mode(self, prompt_text: str) -> str:
        m = MODE_DIRECTIVE_RE.search(prompt_text)
        if m:
            return m.group(1)
        return self.default_mode

    @staticmethod
    def _maybe_sleep(directives: dict[str, str]) -> None:
        raw = directives.get("sleep_ms")
        if raw is None:
            return
        try:
            ms = min(max(int(raw.strip()), 0), 5000)
        except ValueError:
            return
        if ms > 0:
            time.sleep(ms / 1000.0)

    def _run_bb_mcp_mode(
        self, session_id: str, session: dict[str, Any], directives: dict[str, str]
    ) -> dict[str, Any]:
        servers = session.get("stdio_servers", [])
        if not servers:
            raise RuntimeError("No stdio mcpServers provided to session/new for bb_mcp mode")
        srv = servers[0]
        agent_id = (
            directives.get("agent")
            or srv["env"].get("QIOQIO_AGENT_ID")
            or os.environ.get("QIOQIO_AGENT_ID", "mock-acp-agent")
        )
        claim_key = directives.get("key", "worker/task-1")
        read_key = directives.get("read_key", directives.get("key", "planner/task-1"))
        write_key = directives.get("write_key", "worker/finding-1")
        write_val = directives.get("value", f"finding from {agent_id}")

        self.emit_thought(session_id, "Connecting to injected bb-mcp server via stdio NDJSON.")
        with McpStdioClient(srv["command"], srv["args"], srv["env"], session.get("cwd")) as client:
            with self.state_lock:
                self.active_children.append(client)
            try:
                tool_names = client.handshake_and_list_tools()
                claim_tool = resolve_tool_name(tool_names, ["claim_intent", "claim"])
                read_tool = resolve_tool_name(tool_names, ["read"])
                write_tool = resolve_tool_name(tool_names, ["write"])
                release_tool = resolve_tool_name(tool_names, ["release_intent", "release"])
                list_tool = resolve_tool_name(tool_names, ["list"])

                results: dict[str, Any] = {"tools": tool_names}

                if claim_tool:
                    lease_directive = directives.get("lease_secs")
                    claim_preview_args: dict[str, Any] = {"key": claim_key, "owner": agent_id}
                    claim_call_args: dict[str, Any] = {
                        "key": claim_key,
                        "owner": agent_id,
                        "note": "acp worker",
                    }
                    if lease_directive is None:
                        claim_preview_args["lease_secs"] = 60
                        claim_call_args["lease_secs"] = 60
                    elif lease_directive.strip().lower() != "omit":
                        lease_val = int(lease_directive.strip())
                        claim_preview_args["lease_secs"] = lease_val
                        claim_call_args["lease_secs"] = lease_val

                    self.emit_tool_call(
                        session_id,
                        "mcp-claim-1",
                        "Claim blackboard intent",
                        claim_tool,
                        claim_preview_args,
                    )
                    claim_res = client.call_tool(claim_tool, claim_call_args)
                    results["claim"] = claim_res
                    self.emit_tool_call_update(session_id, "mcp-claim-1", "completed", claim_res)

                if read_tool:
                    self.emit_tool_call(
                        session_id,
                        "mcp-read-1",
                        "Read blackboard entry",
                        read_tool,
                        {"key": read_key},
                        kind="read",
                    )
                    read_res = client.call_tool(read_tool, {"key": read_key})
                    results["read"] = read_res
                    self.emit_tool_call_update(session_id, "mcp-read-1", "completed", read_res)
                elif list_tool:
                    results["list"] = client.call_tool(list_tool, {"top_k": 16})

                if write_tool:
                    self.emit_tool_call(
                        session_id,
                        "mcp-write-1",
                        "Write finding to working layer",
                        write_tool,
                        {
                            "key": write_key,
                            "layer": "working",
                            "kind": "finding",
                            "value": write_val,
                            "author": agent_id,
                        },
                        kind="edit",
                    )
                    write_res = client.call_tool(
                        write_tool,
                        {
                            "key": write_key,
                            "layer": "working",
                            "kind": "finding",
                            "value": write_val,
                            "author": agent_id,
                        },
                    )
                    results["write"] = write_res
                    self.emit_tool_call_update(session_id, "mcp-write-1", "completed", write_res)

                if release_tool:
                    self.emit_tool_call(
                        session_id,
                        "mcp-release-1",
                        "Release blackboard intent",
                        release_tool,
                        {"key": claim_key, "owner": agent_id},
                    )
                    rel_res = client.call_tool(
                        release_tool, {"key": claim_key, "owner": agent_id}
                    )
                    results["release"] = rel_res
                    self.emit_tool_call_update(session_id, "mcp-release-1", "completed", rel_res)

                self.emit_message(session_id, json.dumps({"mode": "bb_mcp", "results": results}))
                return {"stopReason": "end_turn"}
            finally:
                rc = client.close()
                log_err(f"bb-mcp child exited with code={rc}")
                with self.state_lock:
                    if client in self.active_children:
                        self.active_children.remove(client)

    def _find_qioqio_bin(self) -> str:
        env_bin = os.environ.get("QIOQIO_HARNESS_BIN")
        if env_bin:
            return env_bin
        found = shutil.which("qioqio-harness")
        return found if found else "qioqio-harness"

    def _run_bb_cli(self, args: list[str], cwd: str | None) -> tuple[int, str, str]:
        cmd = [self._find_qioqio_bin(), "bb", *args]
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            cwd=cwd or None,
            timeout=10,
        )
        return proc.returncode, proc.stdout.strip(), proc.stderr.strip()

    def _run_cli_bb_fallback(
        self, session_id: str, session: dict[str, Any], directives: dict[str, str]
    ) -> dict[str, Any]:
        store = directives.get("store") or os.environ.get("QIOQIO_BLACKBOARD_PATH")
        if not store:
            raise RuntimeError("QIOQIO_BLACKBOARD_PATH is not set for cli_bb_fallback")
        backend = directives.get("backend", "jsonl")
        agent_id = directives.get("agent") or os.environ.get("QIOQIO_AGENT_ID", "mock-acp-agent")
        claim_key = directives.get("key", "worker/cli-task-1")
        read_key = directives.get("read_key", "planner/task-1")
        write_key = directives.get("write_key", "worker/cli-finding-1")
        write_val = directives.get("value", f"cli finding from {agent_id}")
        cwd = session.get("cwd")

        self.emit_thought(session_id, "Using qioqio-harness bb CLI fallback.")
        ops: dict[str, Any] = {}
        for op_name, op_args in [
            (
                "claim",
                [
                    "claim",
                    "--store",
                    store,
                    "--backend",
                    backend,
                    "--key",
                    claim_key,
                    "--owner",
                    agent_id,
                    "--lease-secs",
                    "60",
                    "--json",
                ],
            ),
            (
                "read",
                ["read", "--store", store, "--backend", backend, "--key", read_key, "--json"],
            ),
            (
                "write",
                [
                    "write",
                    "--store",
                    store,
                    "--backend",
                    backend,
                    "--key",
                    write_key,
                    "--layer",
                    "working",
                    "--kind",
                    "finding",
                    "--value",
                    write_val,
                    "--author",
                    agent_id,
                    "--json",
                ],
            ),
            (
                "release",
                [
                    "release",
                    "--store",
                    store,
                    "--backend",
                    backend,
                    "--key",
                    claim_key,
                    "--owner",
                    agent_id,
                    "--json",
                ],
            ),
        ]:
            call_id = f"cli-{op_name}-1"
            self.emit_tool_call(session_id, call_id, f"bb {op_name}", f"bb_{op_name}", op_args)
            rc, out, err = self._run_bb_cli(op_args, cwd)
            ops[op_name] = {"rc": rc, "stdout": out, "stderr": err}
            status = "completed" if rc == 0 else "failed"
            self.emit_tool_call_update(session_id, call_id, status, ops[op_name])

        self.emit_message(session_id, json.dumps({"mode": "cli_bb_fallback", "ops": ops}))
        return {"stopReason": "end_turn"}

    def _run_bb_conflict_mode(
        self, session_id: str, session: dict[str, Any], directives: dict[str, str]
    ) -> dict[str, Any]:
        claim_key = directives.get("key", "shared/contested-key")
        agent_id = directives.get("agent") or os.environ.get("QIOQIO_AGENT_ID", "mock-acp-agent")
        servers = session.get("stdio_servers", [])

        self.emit_thought(session_id, f"Attempting contested claim_intent on {claim_key}.")
        self.emit_tool_call(
            session_id,
            "conflict-claim-1",
            "Contested claim_intent",
            "claim_intent",
            {"key": claim_key, "owner": agent_id},
        )

        claimed = False
        detail: Any = None
        if servers:
            srv = servers[0]
            with McpStdioClient(srv["command"], srv["args"], srv["env"], session.get("cwd")) as client:
                with self.state_lock:
                    self.active_children.append(client)
                try:
                    tool_names = client.handshake_and_list_tools()
                    claim_tool = resolve_tool_name(tool_names, ["claim_intent", "claim"])
                    if not claim_tool:
                        raise RuntimeError("No claim_intent tool advertised by bb-mcp")
                    res = client.call_tool(
                        claim_tool, {"key": claim_key, "owner": agent_id, "lease_secs": 60}
                    )
                    detail = res
                    structured = res.get("structuredContent")
                    if isinstance(structured, dict) and "claimed" in structured:
                        claimed = bool(structured["claimed"])
                    else:
                        text_blob = " ".join(
                            c.get("text", "")
                            for c in res.get("content", [])
                            if isinstance(c, dict)
                        ).lower()
                        claimed = (not res.get("isError", False)) and (
                            "\"claimed\":true" in text_blob.replace(" ", "")
                            or "acquired" in text_blob
                            or text_blob.strip() == "true"
                        )
                finally:
                    with self.state_lock:
                        if client in self.active_children:
                            self.active_children.remove(client)
        else:
            store = directives.get("store") or os.environ.get("QIOQIO_BLACKBOARD_PATH", "")
            backend = directives.get("backend", "jsonl")
            rc, out, err = self._run_bb_cli(
                [
                    "claim",
                    "--store",
                    store,
                    "--backend",
                    backend,
                    "--key",
                    claim_key,
                    "--owner",
                    agent_id,
                    "--lease-secs",
                    "60",
                    "--json",
                ],
                session.get("cwd"),
            )
            detail = {"rc": rc, "stdout": out, "stderr": err}
            if rc == 0:
                try:
                    parsed = json.loads(out)
                    claimed = bool(parsed.get("claimed", False))
                except ValueError:
                    claimed = "true" in out.lower()

        status_label = "acquired" if claimed else "conflict_blocked"
        self.emit_tool_call_update(
            session_id,
            "conflict-claim-1",
            "completed" if claimed else "failed",
            {"status": status_label, "detail": detail},
        )
        self.emit_message(
            session_id,
            json.dumps(
                {
                    "mode": "bb_conflict",
                    "key": claim_key,
                    "claimed": claimed,
                    "status": status_label,
                    "detail": detail,
                }
            ),
        )
        return {"stopReason": "end_turn"}

    def _run_file_mutation_mode(
        self, session_id: str, session: dict[str, Any], directives: dict[str, str]
    ) -> dict[str, Any]:
        cwd = session.get("cwd") or os.getcwd()
        rel_path = directives.get("file", "mock_acp_output.txt")
        content = directives.get("content", "mutated by mock_acp_agent\n")
        target = os.path.join(cwd, rel_path) if not os.path.isabs(rel_path) else rel_path
        self.emit_tool_call(
            session_id,
            "file-mut-1",
            f"Write {rel_path}",
            "write_file",
            {"path": target},
            kind="edit",
        )
        parent = os.path.dirname(target)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(target, "w", encoding="utf-8") as f:
            f.write(content)
        self._maybe_sleep(directives)
        self.emit_tool_call_update(
            session_id, "file-mut-1", "completed", {"path": target, "bytes": len(content)}
        )
        self.emit_message(session_id, f"wrote {target}")
        return {"stopReason": "end_turn"}

    @staticmethod
    def _normalize_perm_locations(raw: Any) -> list[dict[str, str]]:
        items: list[Any]
        if isinstance(raw, list):
            items = raw
        elif isinstance(raw, str):
            stripped = raw.strip()
            if not stripped:
                return []
            if stripped.startswith("["):
                parsed = json.loads(stripped)
                items = parsed if isinstance(parsed, list) else []
            else:
                items = [part.strip() for part in stripped.split(",") if part.strip()]
        else:
            return []
        out: list[dict[str, str]] = []
        for entry in items:
            if isinstance(entry, str) and entry:
                out.append({"path": entry})
            elif isinstance(entry, dict) and isinstance(entry.get("path"), str):
                out.append({"path": entry["path"]})
        return out

    def _build_perm_tool_call(
        self, spec: dict[str, Any], default_id: str
    ) -> dict[str, Any]:
        tc: dict[str, Any] = {
            "toolCallId": spec.get("id") or spec.get("toolCallId") or default_id,
            "title": spec.get("title") or "Guarded action",
        }
        if spec.get("name"):
            tc["name"] = spec["name"]
        if spec.get("kind"):
            tc["kind"] = spec["kind"]
        if "locations" in spec and spec["locations"] is not None:
            locs = self._normalize_perm_locations(spec["locations"])
            if locs:
                tc["locations"] = locs
        if "rawInput" in spec and spec["rawInput"] is not None:
            tc["rawInput"] = spec["rawInput"]
        return tc

    def _run_permission_mode(
        self, session_id: str, cancel_ev: threading.Event, directives: dict[str, str]
    ) -> dict[str, Any]:
        perm_keys = (
            "perm_cases",
            "perm_cases_b64",
            "perm_id",
            "perm_title",
            "perm_name",
            "perm_kind",
            "perm_locations",
            "perm_location",
            "perm_input_json",
        )
        has_directives = any(k in directives for k in perm_keys)

        if "perm_cases" in directives or "perm_cases_b64" in directives:
            if "perm_cases_b64" in directives:
                raw_cases = base64.b64decode(directives["perm_cases_b64"]).decode("utf-8")
            else:
                raw_cases = directives["perm_cases"]
            cases = json.loads(raw_cases)
            if not isinstance(cases, list):
                raise RuntimeError("perm_cases must decode to a JSON array")
            results: list[dict[str, Any]] = []
            for idx, case in enumerate(cases, start=1):
                if cancel_ev.is_set():
                    return {"stopReason": "cancelled"}
                if not isinstance(case, dict):
                    raise RuntimeError("each perm_cases entry must be a JSON object")
                tc = self._build_perm_tool_call(case, f"perm-call-{idx}")
                self.emit_thought(
                    session_id,
                    f"Requesting client permission for {tc['title']}.",
                )
                status, resp = self.send_client_request(
                    "session/request_permission",
                    {
                        "sessionId": session_id,
                        "toolCall": tc,
                        "options": [
                            {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"},
                        ],
                    },
                    cancel_ev,
                )
                if status == "cancelled":
                    if cancel_ev.is_set():
                        return {"stopReason": "cancelled"}
                    results.append(
                        {
                            "id": tc["toolCallId"],
                            "title": tc["title"],
                            "outcome": "cancelled",
                            "optionId": None,
                        }
                    )
                    continue
                if status == "timeout" or resp is None:
                    raise RuntimeError("Timed out waiting for session/request_permission response")
                if "error" in resp and resp["error"] is not None:
                    raise RuntimeError(f"Permission request failed: {resp['error']}")
                outcome = (resp.get("result") or {}).get("outcome", {})
                if isinstance(outcome, dict) and outcome.get("outcome") == "cancelled":
                    results.append(
                        {
                            "id": tc["toolCallId"],
                            "title": tc["title"],
                            "outcome": "cancelled",
                            "optionId": None,
                        }
                    )
                else:
                    option_id = outcome.get("optionId") if isinstance(outcome, dict) else None
                    results.append(
                        {
                            "id": tc["toolCallId"],
                            "title": tc["title"],
                            "outcome": outcome.get("outcome") if isinstance(outcome, dict) else None,
                            "optionId": option_id,
                        }
                    )
            self.emit_message(session_id, json.dumps({"mode": "permission", "results": results}))
            return {"stopReason": "end_turn"}

        if has_directives:
            spec: dict[str, Any] = {
                "id": directives.get("perm_id", "perm-call-1"),
                "title": directives.get("perm_title", "Guarded action"),
                "name": directives.get("perm_name"),
                "kind": directives.get("perm_kind"),
                "locations": directives.get("perm_locations", directives.get("perm_location")),
            }
            if "perm_input_json" in directives:
                spec["rawInput"] = json.loads(directives["perm_input_json"])
            tool_call = self._build_perm_tool_call(spec, "perm-call-1")
        else:
            tool_call = {"toolCallId": "perm-call-1", "title": "Guarded action"}

        self.emit_thought(session_id, "Requesting client permission before continuing.")
        status, resp = self.send_client_request(
            "session/request_permission",
            {
                "sessionId": session_id,
                "toolCall": tool_call,
                "options": [
                    {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"},
                ],
            },
            cancel_ev,
        )
        if status == "cancelled":
            return {"stopReason": "cancelled"}
        if status == "timeout" or resp is None:
            raise RuntimeError("Timed out waiting for session/request_permission response")
        if "error" in resp and resp["error"] is not None:
            raise RuntimeError(f"Permission request failed: {resp['error']}")
        outcome = (resp.get("result") or {}).get("outcome", {})
        if isinstance(outcome, dict) and outcome.get("outcome") == "cancelled":
            self.emit_message(session_id, "permission cancelled by client")
            return {"stopReason": "cancelled"}
        option_id = outcome.get("optionId") if isinstance(outcome, dict) else None
        if directives.get("perm_abort_empty") == "1" and option_id == "reject-once":
            return {"stopReason": "end_turn"}
        self.emit_message(
            session_id,
            json.dumps({"mode": "permission", "outcome": outcome, "optionId": option_id}),
        )
        return {"stopReason": "end_turn"}

    def _run_harness_mcp_mode(
        self,
        session_id: str,
        session: dict[str, Any],
        cancel_ev: threading.Event,
        directives: dict[str, str],
    ) -> dict[str, Any]:
        servers = session.get("stdio_servers", [])
        target_srv = None
        for srv in servers:
            if isinstance(srv, dict) and srv.get("name") == "qioqio-harness":
                target_srv = srv
                break
        if target_srv is None:
            raise RuntimeError(
                f"qioqio-harness MCP server not injected; saw {[s.get('name') for s in servers if isinstance(s, dict)]}"
            )

        target_scenario = directives.get("switch_to", "code-audit")
        reason = directives.get("switch_reason", "live ACP MCP scenario switch")
        call_todo = directives.get("call_todo", "1") != "0"
        call_plan = directives.get("call_plan", "1") != "0"

        # 1. Ask ACP host permission for the MCP switch_scenario tool call first (verifies guard allowlist).
        perm_status, perm_resp = self.send_client_request(
            "session/request_permission",
            {
                "sessionId": session_id,
                "toolCall": {
                    "toolCallId": "harness-mcp-perm-1",
                    "title": "Run mcp_qioqio-harness_switch_scenario",
                    "name": "mcp_qioqio-harness_switch_scenario",
                    "kind": "other",
                    "rawInput": {"scenario": target_scenario, "reason": reason},
                },
                "options": [
                    {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"},
                ],
            },
            cancel_ev,
        )
        if perm_status != "ok" or perm_resp is None:
            raise RuntimeError(f"switch_scenario permission failed: status={perm_status}")
        switch_perm_option = (
            (perm_resp.get("result") or {}).get("outcome", {}).get("optionId")
        )

        # 2. Connect to qioqio-harness MCP server over stdio and exercise all control tools.
        with McpStdioClient(
            target_srv["command"],
            target_srv["args"],
            target_srv["env"],
            session.get("cwd"),
        ) as client:
            with self.state_lock:
                self.active_children.append(client)
            try:
                tool_names = client.handshake_and_list_tools()
                status_before = client.call_tool("harness_status", {"section": "modules"})
                switch_res = client.call_tool(
                    "switch_scenario",
                    {"scenario": target_scenario, "reason": reason},
                )
                status_after = client.call_tool("harness_status", {"section": "modules"})
                todo_res = None
                if call_todo and "todo" in tool_names:
                    todo_res = client.call_tool(
                        "todo",
                        {
                            "action": "write",
                            "todos": [
                                {
                                    "id": "t1",
                                    "content": "Inspect target contract",
                                    "status": "completed",
                                },
                                {
                                    "id": "t2",
                                    "content": "Write audit report",
                                    "status": "in_progress",
                                },
                            ],
                        },
                    )
                plan_res = None
                if call_plan and "update_plan" in tool_names:
                    plan_res = client.call_tool(
                        "update_plan",
                        {
                            "current_task": "Write audit report",
                            "steps": [
                                {"id": "s1", "title": "Fetch source", "status": "completed"},
                                {"id": "s2", "title": "Draft report", "status": "in_progress"},
                            ],
                            "milestones": [
                                {"id": "m1", "title": "Audit complete", "status": "active"}
                            ],
                        },
                    )
            finally:
                with self.state_lock:
                    if client in self.active_children:
                        self.active_children.remove(client)

        # 3. Optional follow-up permission probe in the SAME turn to verify dynamic AcpPolicyGuard reload.
        followup_option = None
        if "after_perm_json" in directives:
            case = json.loads(directives["after_perm_json"])
            tc = self._build_perm_tool_call(case, "after-switch-perm-1")
            f_status, f_resp = self.send_client_request(
                "session/request_permission",
                {
                    "sessionId": session_id,
                    "toolCall": tc,
                    "options": [
                        {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"},
                    ],
                },
                cancel_ev,
            )
            if f_status != "ok" or f_resp is None:
                raise RuntimeError(f"follow-up permission failed: status={f_status}")
            followup_option = (
                (f_resp.get("result") or {}).get("outcome", {}).get("optionId")
            )

        self.emit_message(
            session_id,
            json.dumps(
                {
                    "mode": "harness_mcp",
                    "serverNames": [
                        s.get("name") for s in servers if isinstance(s, dict)
                    ],
                    "tools": tool_names,
                    "switchPermOption": switch_perm_option,
                    "statusBefore": status_before,
                    "switchResult": switch_res,
                    "statusAfter": status_after,
                    "todoResult": todo_res,
                    "planResult": plan_res,
                    "followupOptionId": followup_option,
                }
            ),
        )
        return {"stopReason": "end_turn"}

    def _run_cancel_slow_mode(
        self, session_id: str, cancel_ev: threading.Event, directives: dict[str, str]
    ) -> dict[str, Any]:
        max_wait = float(directives.get("wait_secs", "5.0"))
        self.emit_thought(session_id, "Starting long-running operation; listening for cancel.")
        deadline = time.monotonic() + max_wait
        while time.monotonic() < deadline:
            if cancel_ev.is_set() or self.eof_event.is_set():
                self.emit_message(session_id, "cancelled during execution")
                return {"stopReason": "cancelled"}
            time.sleep(0.02)
        self.emit_message(session_id, "completed without cancellation")
        return {"stopReason": "end_turn"}

    def _run_env_echo_mode(self, session_id: str) -> dict[str, Any]:
        payload = {
            "mode": "env_echo",
            "QIOQIO_BLACKBOARD_PATH": os.environ.get("QIOQIO_BLACKBOARD_PATH"),
            "QIOQIO_SESSION_ID": os.environ.get("QIOQIO_SESSION_ID"),
            "QIOQIO_AGENT_ID": os.environ.get("QIOQIO_AGENT_ID"),
        }
        self.emit_message(session_id, json.dumps(payload))
        return {"stopReason": "end_turn"}

    def _run_session_echo_mode(
        self, session_id: str, prompt_count: int, total_sessions: int
    ) -> dict[str, Any]:
        # Reports which ACP session the prompt landed on and how many prompts
        # that session has served, so callers can assert subprocess/session
        # reuse across turns (persistent sessions) vs per-turn cold starts.
        payload = {
            "mode": "session_echo",
            "sessionId": session_id,
            "sessionPrompts": prompt_count,
            "totalSessions": total_sessions,
        }
        self.emit_message(session_id, json.dumps(payload))
        return {"stopReason": "end_turn"}

    def handle_session_prompt(self, req_id: Any, params: dict[str, Any]) -> None:
        session_id = params.get("sessionId")
        if not isinstance(session_id, str) or session_id not in self.sessions:
            self.send_error(req_id, -32602, f"Unknown sessionId: {session_id!r}")
            return

        session = self.sessions[session_id]
        cancel_ev = self.cancel_events[session_id]
        cancel_ev.clear()
        with self.state_lock:
            session["prompt_count"] = int(session.get("prompt_count", 0)) + 1
            prompt_count = session["prompt_count"]
            total_sessions = self.session_counter

        prompt_text = extract_prompt_text(params)
        mode = self._effective_mode(prompt_text)
        directives = parse_directives(prompt_text)

        try:
            if mode == "error":
                self.send_error(req_id, -32603, "Simulated internal ACP agent error")
                return
            if mode == "echo":
                self.emit_thought(session_id, "Processing prompt in echo mode.")
                if "tool_name" in directives or "sleep_ms" in directives:
                    tname = directives.get("tool_name", "mock_read")
                    self.emit_tool_call(
                        session_id,
                        "echo-tool-1",
                        tname,
                        tname,
                        {"prompt": prompt_text},
                        kind="read",
                    )
                    self._maybe_sleep(directives)
                    self.emit_tool_call_update(
                        session_id, "echo-tool-1", "completed", {"ok": True}
                    )
                self.emit_message(session_id, f"echo: {prompt_text}")
                result = {"stopReason": "end_turn"}
            elif mode == "bb_mcp":
                result = self._run_bb_mcp_mode(session_id, session, directives)
            elif mode == "harness_mcp":
                result = self._run_harness_mcp_mode(session_id, session, cancel_ev, directives)
            elif mode == "cli_bb_fallback":
                result = self._run_cli_bb_fallback(session_id, session, directives)
            elif mode == "bb_conflict":
                result = self._run_bb_conflict_mode(session_id, session, directives)
            elif mode == "file_mutation":
                result = self._run_file_mutation_mode(session_id, session, directives)
            elif mode == "permission":
                result = self._run_permission_mode(session_id, cancel_ev, directives)
            elif mode == "cancel_slow":
                result = self._run_cancel_slow_mode(session_id, cancel_ev, directives)
            elif mode == "env_echo":
                result = self._run_env_echo_mode(session_id)
            elif mode == "session_echo":
                result = self._run_session_echo_mode(
                    session_id, prompt_count, total_sessions
                )
            else:
                self.send_error(req_id, -32602, f"Unsupported mock mode: {mode}")
                return

            if "usage" in directives and isinstance(result, dict):
                parts = [int(x.strip()) for x in directives["usage"].split(",") if x.strip()]
                in_tok = parts[0] if len(parts) > 0 else 0
                out_tok = parts[1] if len(parts) > 1 else 0
                cached_tok = parts[2] if len(parts) > 2 else 0
                total_tok = in_tok + out_tok + cached_tok
                self.send_session_update(
                    session_id,
                    {
                        "sessionUpdate": "usage_update",
                        "used": total_tok,
                        "size": 100000,
                        "_meta": {
                            "input_tokens": in_tok,
                            "output_tokens": out_tok,
                            "cached_tokens": cached_tok,
                        },
                    },
                )
                result["usage"] = {
                    "totalTokens": total_tok,
                    "inputTokens": in_tok,
                    "outputTokens": out_tok,
                    "cachedReadTokens": cached_tok,
                }

            self.send_result(req_id, result)
        except Exception as exc:
            log_err(f"session/prompt failure in mode={mode}: {exc}")
            self.send_error(req_id, -32603, f"Mock agent error ({mode}): {exc}")

    def dispatch_line(self, raw_line: str) -> None:
        text = raw_line.strip()
        if not text:
            return
        try:
            msg = json.loads(text)
        except json.JSONDecodeError as exc:
            self.send_error(None, -32700, f"Parse error: {exc}")
            return

        if isinstance(msg, list):
            self.send_error(None, -32600, "JSON-RPC batch arrays are not supported")
            return
        if not isinstance(msg, dict):
            self.send_error(None, -32600, "Invalid Request: expected JSON object")
            return

        # Response to an agent-initiated request (e.g., session/request_permission)
        if "method" not in msg and "id" in msg:
            resp_id = msg["id"]
            with self.state_lock:
                pending = self.pending_client_responses.pop(resp_id, None)
            if pending is not None:
                ev, holder = pending
                holder.update(msg)
                ev.set()
            return

        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params")
        if params is None:
            params = {}
        if not isinstance(method, str) or not isinstance(params, dict):
            if req_id is not None:
                self.send_error(req_id, -32600, "Invalid JSON-RPC request shape")
            return

        if method == "session/cancel":
            sid = params.get("sessionId")
            if isinstance(sid, str) and sid in self.cancel_events:
                self.cancel_events[sid].set()
            return

        if req_id is None:
            # Unknown notification; ignore cleanly per JSON-RPC 2.0
            return

        if method == "initialize":
            self.handle_initialize(req_id, params)
        elif method == "authenticate":
            self.handle_authenticate(req_id, params)
        elif method == "session/new":
            self.handle_session_new(req_id, params)
        elif method == "session/set_config_option":
            self.handle_set_config_option(req_id, params)
        elif method == "session/prompt":
            t = threading.Thread(
                target=self.handle_session_prompt, args=(req_id, params), daemon=True
            )
            self.prompt_threads.append(t)
            t.start()
        else:
            self.send_error(req_id, -32601, f"Method not found: {method}")

    def run(self) -> int:
        try:
            while True:
                raw = sys.stdin.buffer.readline()
                if not raw:
                    break
                line = raw.decode("utf-8", errors="replace")
                self.dispatch_line(line)
        finally:
            self.eof_event.set()
            for ev in self.cancel_events.values():
                ev.set()
            for t in self.prompt_threads:
                t.join(timeout=0.3)
            with self.state_lock:
                children = list(self.active_children)
            for child in children:
                child.close()
        return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Offline Mock ACP v1 Agent")
    parser.add_argument(
        "--mode",
        default=os.environ.get("MOCK_ACP_MODE")
        or os.environ.get("QIOQIO_MOCK_ACP_MODE")
        or "echo",
        help="Default mock ACP behavior mode",
    )
    parser.add_argument(
        "--advertise-config-options",
        action="store_true",
        help="Advertise model and thought_level configOptions from session/new",
    )
    args = parser.parse_args()
    agent = MockAcpAgent(
        default_mode=args.mode,
        advertise_config_options=args.advertise_config_options,
    )
    return agent.run()


if __name__ == "__main__":
    sys.exit(main())
