import json
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

from gateway.websocket import OP_CLOSE, OP_PING, OP_PONG, accept_key, encode_frame
from tests.ws_client import WSClient

ROOT = Path(__file__).resolve().parents[1]


def free_port() -> int:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def wait_health(port: int, timeout: float = 10.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1) as response:
                if response.status == 200:
                    return
        except OSError:
            pass
        time.sleep(0.05)
    raise RuntimeError("gateway did not become healthy")


def start_gateway(port: int, log: Path, *extra: str) -> subprocess.Popen:
    return subprocess.Popen(
        [
            sys.executable,
            "-m",
            "gateway.mock_gateway",
            "--port",
            str(port),
            "--log",
            str(log),
            "--delay",
            "0.002",
            *extra,
        ],
        cwd=str(ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def stop(proc: subprocess.Popen) -> None:
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def records(log: Path) -> list[dict]:
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines() if line.strip()]


@pytest.fixture()
def ws_gateway(tmp_path):
    port = free_port()
    log = tmp_path / "ws.jsonl"
    proc = start_gateway(port, log, "--tool-mode", "force")
    wait_health(port)
    yield port, log
    stop(proc)


@pytest.fixture()
def ws_upstream(tmp_path):
    upstream_port = free_port()
    ws_port = free_port()
    upstream_log = tmp_path / "upstream.jsonl"
    ws_log = tmp_path / "ws.jsonl"
    upstream = start_gateway(upstream_port, upstream_log, "--tool-mode", "force")
    ws = start_gateway(
        ws_port,
        ws_log,
        "--tool-mode",
        "off",
        "--ws-upstream-url",
        f"http://127.0.0.1:{upstream_port}/v1/responses",
    )
    wait_health(upstream_port)
    wait_health(ws_port)
    yield ws_port, upstream_port, ws_log, upstream_log, upstream
    stop(ws)
    stop(upstream)


TOOLS = [
    {
        "type": "function",
        "name": "exec_command",
        "description": "run a command",
        "parameters": {
            "type": "object",
            "properties": {"cmd": {"type": "string"}},
            "required": ["cmd"],
        },
    }
]


def test_handshake_and_text_streaming(ws_gateway):
    port, log = ws_gateway
    client = WSClient(port=port)
    try:
        assert client.handshake_headers["upgrade"].lower() == "websocket"
        assert client.handshake_headers["connection"].lower() == "upgrade"
        assert "sec-websocket-extensions" not in client.handshake_headers
        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5",
                "stream": True,
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "hello websocket"}],
                    }
                ],
                "tools": [],
            }
        )
        completed, events = client.recv_until("response.completed")
        types = [event["type"] for event in events]
        assert types[0] == "response.created"
        assert types[-1] == "response.completed"
        assert "response.output_text.delta" in types
        assert "response.output_item.done" in types
        deltas = "".join(
            event.get("delta", "") for event in events if event["type"] == "response.output_text.delta"
        )
        assert "AGENT_ROUTER_WS_MOCK_OK" in deltas
        assert completed["response"]["status"] == "completed"
        assert completed["response"]["id"] == events[0]["response"]["id"]
        sequence = [event["sequence_number"] for event in events]
        assert sequence == sorted(sequence)
    finally:
        client.close()

    time.sleep(0.2)
    entries = records(log)
    request = next(entry for entry in entries if entry["event"] == "websocket_request")
    response = next(entry for entry in entries if entry["event"] == "websocket_response")
    assert request["message_type"] == "response.create"
    assert request["original_model"] == "gpt-5"
    assert response["event_type"] == "response.completed"
    assert response["events_sent"] == len(events)
    assert request["prompt_chars"] > 0
    assert "text" not in request


def test_tool_call_and_multiturn(ws_gateway):
    port, log = ws_gateway
    client = WSClient(port=port)
    try:
        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5",
                "stream": True,
                "input": "run the echo command",
                "tools": TOOLS,
            }
        )
        completed, events = client.recv_until("response.completed")
        done = [event for event in events if event["type"] == "response.output_item.done"]
        assert done, events
        item = done[-1]["item"]
        assert item["type"] == "function_call"
        assert item["name"] == "exec_command"
        assert "AGENT_ROUTER_WS_TOOL_OK" in item["arguments"]
        call_id = item["call_id"]

        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5",
                "stream": True,
                "previous_response_id": completed["response"]["id"],
                "input": [
                    {
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": "AGENT_ROUTER_WS_TOOL_OK",
                    }
                ],
                "tools": TOOLS,
            }
        )
        completed2, events2 = client.recv_until("response.completed")
        deltas = "".join(
            event.get("delta", "") for event in events2 if event["type"] == "response.output_text.delta"
        )
        assert "AGENT_ROUTER_WS_MOCK_OK" in deltas
        assert completed2["response"]["id"] != completed["response"]["id"]
    finally:
        client.close()

    time.sleep(0.2)
    requests = [entry for entry in records(log) if entry["event"] == "websocket_request"]
    assert len(requests) == 2
    assert requests[0]["tool_name"] == "exec_command"
    assert requests[1]["tool_name"] == ""
    assert requests[1]["previous_response_id"] == completed["response"]["id"]


def test_warmup_generate_false(ws_gateway):
    port, _ = ws_gateway
    client = WSClient(port=port)
    try:
        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5",
                "stream": True,
                "input": [],
                "generate": False,
            }
        )
        completed, events = client.recv_until("response.completed")
        assert [event["type"] for event in events] == [
            "response.created",
            "response.completed",
        ]
        assert completed["response"]["output"] == []
    finally:
        client.close()


def test_ping_pong_and_close(ws_gateway):
    port, _ = ws_gateway
    client = WSClient(port=port)
    try:
        client.send_ping(b"agent-router-ping")
        assert client.wait_pong(b"agent-router-ping") == b"agent-router-ping"
        client.send_close(1000, "normal")
        opcode, payload = client.recv_message()
        assert opcode == OP_CLOSE
        assert payload[:2] == b"\x03\xe8"
    finally:
        client.close()


def test_interrupt_and_socket_reuse(ws_gateway):
    # A slower delay gives the interrupt a deterministic window.
    port = free_port()
    log_path = Path("/tmp") / f"ws-interrupt-{port}.jsonl"
    proc = subprocess.Popen(
        [
            sys.executable,
            "-m",
            "gateway.mock_gateway",
            "--port",
            str(port),
            "--log",
            str(log_path),
            "--delay",
            "0.05",
            "--tool-mode",
            "off",
        ],
        cwd=str(ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    wait_health(port)
    client = WSClient(port=port)
    try:
        client.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "interrupt"})
        created = client.recv_json()
        assert created["type"] == "response.created"
        response_id = created["response"]["id"]
        client.send_json(
            {
                "type": "response.interrupt",
                "response_id": response_id,
                "mode": "discard_partial_items",
            }
        )
        seen = []
        for _ in range(200):
            event = client.recv_json()
            seen.append(event["type"])
            if event["type"] == "response.incomplete":
                break
        assert "response.interrupt.accepted" in seen
        assert seen[-1] == "response.incomplete"

        client.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "again"})
        completed, _ = client.recv_until("response.completed")
        assert completed["response"]["status"] == "completed"
    finally:
        client.close()
        stop(proc)
        log_path.unlink(missing_ok=True)


def test_websocket_to_http_sse_conversion(ws_upstream):
    ws_port, upstream_port, ws_log, upstream_log, _ = ws_upstream
    client = WSClient(port=ws_port)
    try:
        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5",
                "stream": True,
                "input": "run the echo command",
                "tools": TOOLS,
            }
        )
        completed, events = client.recv_until("response.completed")
        item = [event for event in events if event["type"] == "response.output_item.done"][-1]["item"]
        assert item["name"] == "exec_command"
        assert "AGENT_ROUTER_TOOL_OK" in item["arguments"]

        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5",
                "stream": True,
                "previous_response_id": completed["response"]["id"],
                "input": [
                    {
                        "type": "function_call_output",
                        "call_id": item["call_id"],
                        "output": "AGENT_ROUTER_TOOL_OK",
                    }
                ],
                "tools": TOOLS,
            }
        )
        completed2, events2 = client.recv_until("response.completed")
        deltas = "".join(
            event.get("delta", "") for event in events2 if event["type"] == "response.output_text.delta"
        )
        assert "AGENT_ROUTER_MOCK_OK" in deltas
        assert completed2["response"]["status"] == "completed"
    finally:
        client.close()

    time.sleep(0.3)
    ws_entries = records(ws_log)
    assert any(entry.get("upstream") for entry in ws_entries if entry["event"] == "websocket_connected")
    assert any(entry.get("tool_mode") == "upstream_sse" for entry in ws_entries)
    upstream_entries = [entry for entry in records(upstream_log) if entry["event"] == "request"]
    assert len(upstream_entries) == 2
    assert upstream_entries[0]["tool_name"] == "exec_command"
    assert upstream_entries[1]["tool_name"] == ""


def test_unmasked_client_frame_is_rejected(ws_gateway):
    port, _ = ws_gateway
    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
    key = "dGhlIHNhbXBsZSBub25jZQ=="
    sock.sendall(
        (
            "GET /v1/responses HTTP/1.1\r\n"
            "Host: 127.0.0.1\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        ).encode()
    )
    head = b""
    while b"\r\n\r\n" not in head:
        head += sock.recv(1)
    assert b" 101 " in head
    # An unmasked client data frame is a protocol violation.
    sock.sendall(b"\x81\x02hi")
    header = sock.recv(2)
    assert header[0] & 0x0F == OP_CLOSE
    length = header[1] & 0x7F
    payload = sock.recv(length)
    assert int.from_bytes(payload[:2], "big") == 1002
    sock.close()


def test_client_close_midstream_and_reconnect(ws_gateway):
    port, log = ws_gateway
    first = WSClient(port=port)
    first.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "long"})
    created = first.recv_json()
    assert created["type"] == "response.created"
    first.close()
    deadline = time.time() + 3
    while time.time() < deadline:
        if any(r.get("event") == "websocket_disconnected" for r in records(log)):
            break
        time.sleep(0.05)
    assert any(r.get("event") == "websocket_disconnected" for r in records(log))

    second = WSClient(port=port)
    try:
        second.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "again"})
        completed, _ = second.recv_until("response.completed")
        assert completed["response"]["status"] == "completed"
    finally:
        second.close()


def test_upstream_failure_reports_failed_and_keeps_gateway_alive(ws_upstream):
    ws_port, upstream_port, _, _, upstream_proc = ws_upstream
    client = WSClient(port=ws_port)
    try:
        client.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "first"})
        client.recv_until("response.completed")
        stop(upstream_proc)
        time.sleep(0.2)
        client.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "second"})
        failed, _ = client.recv_until("response.failed")
        assert failed["response"]["status"] == "failed"
        # The WebSocket itself stays usable for error reporting.
        client.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "third"})
        failed2, _ = client.recv_until("response.failed")
        assert failed2["response"]["status"] == "failed"
    finally:
        client.close()


def test_sequential_turns_do_not_leak_state(ws_gateway):
    port, log = ws_gateway
    client = WSClient(port=port)
    try:
        for index in range(8):
            client.send_json(
                {
                    "type": "response.create",
                    "model": "gpt-5",
                    "stream": True,
                    "input": f"turn {index}",
                }
            )
            completed, events = client.recv_until("response.completed")
            assert completed["response"]["status"] == "completed"
            assert events[0]["type"] == "response.created"
    finally:
        client.close()
    time.sleep(0.2)
    requests = [r for r in records(log) if r.get("event") == "websocket_request"]
    assert len(requests) == 8
    assert all(r["pid"] == "" for r in requests)


def test_gateway_sigterm_during_stream_exits(tmp_path):
    port = free_port()
    log = tmp_path / "ws.jsonl"
    proc = start_gateway(port, log, "--tool-mode", "off")
    wait_health(port)
    client = WSClient(port=port)
    try:
        client.send_json({"type": "response.create", "model": "gpt-5", "stream": True, "input": "slow"})
        client.recv_json()
        proc.terminate()
        proc.wait(timeout=5)
        assert proc.poll() is not None
    finally:
        client.close()
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)

    assert accept_key("dGhlIHNhbXBsZSBub25jZQ==") == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    masked = encode_frame(OP_PING, b"abc", mask=True)
    assert masked[1] & 0x80
    unmasked = encode_frame(OP_PONG, b"abc", mask=False)
    assert not (unmasked[1] & 0x80)


def test_oversized_message_is_rejected(tmp_path):
    port = free_port()
    log = tmp_path / "ws.jsonl"
    proc = start_gateway(port, log, "--tool-mode", "off", "--max-body", "1024")
    wait_health(port)
    client = WSClient(port=port)
    try:
        client.send_json({"type": "response.create", "model": "gpt-5", "input": "x" * 4000})
        opcode, payload = client.recv_message()
        assert opcode == OP_CLOSE
        assert int.from_bytes(payload[:2], "big") == 1009
    finally:
        client.close()
        stop(proc)
