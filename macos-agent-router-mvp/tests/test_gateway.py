import http.client
import json
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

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
        time.sleep(0.1)
    raise RuntimeError("gateway did not become healthy")


@pytest.fixture()
def gateway(tmp_path):
    port = free_port()
    log = tmp_path / "gateway.jsonl"
    proc = subprocess.Popen(
        [
            sys.executable,
            "-m",
            "gateway.mock_gateway",
            "--port",
            str(port),
            "--log",
            str(log),
            "--delay",
            "0.05",
            # These tests assert the content-based difficulty routing itself
            # (ARCH §10 out-of-scope test mode); the product path never
            # enables it (supervisor argv omits the flag).
            "--route-heuristic",
        ],
        cwd=str(ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    wait_health(port)
    yield port, log
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def post(port: int, path: str, payload: dict, protocol: str) -> tuple[http.client.HTTPResponse, bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    body = json.dumps(payload)
    conn.request(
        "POST",
        path,
        body=body,
        headers={"Content-Type": "application/json", "X-Mock-Protocol": protocol},
    )
    response = conn.getresponse()
    data = response.read()
    conn.close()
    return response, data


def read_records(log: Path) -> list[dict]:
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines() if line.strip()]


def wait_records(log: Path, count: int = 1, timeout: float = 3.0) -> list[dict]:
    deadline = time.time() + timeout
    while time.time() < deadline:
        records = read_records(log)
        if len(records) >= count:
            return records
        time.sleep(0.05)
    return read_records(log)


def test_health_and_stats(gateway):
    port, _ = gateway
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=2) as response:
        health = json.loads(response.read())
    assert health["status"] == "ok"
    assert health["service"] == "agent-router-mock-gateway"
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/stats", timeout=2) as response:
        stats = json.loads(response.read())
    assert stats["requests"] == 0


def test_anthropic_json_and_metadata(gateway):
    port, log = gateway
    payload = {
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 64,
        "stream": False,
        "messages": [{"role": "user", "content": "hello"}],
    }
    response, data = post(port, "/v1/messages", payload, "anthropic_messages")
    assert response.status == 200
    assert response.getheader("x-mock-route") == "mock-fast"
    body = json.loads(data)
    assert "AGENT_ROUTER_MOCK_OK" in body["content"][0]["text"]
    records = wait_records(log, 1)
    assert records[-1]["protocol"] == "anthropic_messages"
    assert records[-1]["original_model"] == "claude-3-5-sonnet-20241022"
    assert "text" not in records[-1]
    assert "authorization" not in records[-1]
    assert "x-api-key" not in records[-1]


def test_anthropic_sse(gateway):
    port, log = gateway
    payload = {
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 128,
        "stream": True,
        "messages": [
            {"role": "user", "content": "Debug and prove a complex race condition step by step"}
        ],
    }
    response, data = post(port, "/v1/messages", payload, "anthropic_messages")
    assert response.status == 200
    assert "text/event-stream" in response.getheader("content-type")
    text = data.decode("utf-8")
    assert "event: message_start" in text
    assert "event: content_block_delta" in text
    assert "event: message_stop" in text
    deltas = []
    for line in text.splitlines():
        if not line.startswith("data: "):
            continue
        try:
            event = json.loads(line[len("data: ") :])
        except json.JSONDecodeError:
            continue
        if event.get("type") == "content_block_delta":
            deltas.append(event["delta"].get("text", ""))
    assert "AGENT_ROUTER_MOCK_OK" in "".join(deltas)
    records = wait_records(log, 1)
    assert records[-1]["stream"] is True
    assert records[-1]["routed_model"] == "mock-strong"
    assert records[-1]["client_disconnected"] is False


def test_openai_chat_and_responses(gateway):
    port, log = gateway
    chat_payload = {
        "model": "gpt-4o-mini",
        "stream": False,
        "messages": [{"role": "user", "content": "hello"}],
    }
    response, data = post(port, "/v1/chat/completions", chat_payload, "openai_chat")
    assert response.status == 200
    assert "AGENT_ROUTER_MOCK_OK" in json.loads(data)["choices"][0]["message"]["content"]

    responses_payload = {
        "model": "gpt-5",
        "stream": False,
        "input": "hello",
    }
    response, data = post(port, "/v1/responses", responses_payload, "openai_responses")
    assert response.status == 200
    body = json.loads(data)
    assert body["object"] == "response"
    assert body["output"][0]["content"][0]["text"].startswith("[mock-fast]")
    records = wait_records(log, 2)
    assert len(records) == 2


def test_sse_cancellation_is_detected(gateway):
    port, log = gateway
    payload = json.dumps(
        {
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 128,
            "stream": True,
            "messages": [{"role": "user", "content": "hello cancellation"}],
        }
    ).encode()
    request = (
        b"POST /v1/messages HTTP/1.1\r\n"
        + f"Host: 127.0.0.1:{port}\r\n".encode()
        + b"Content-Type: application/json\r\n"
        + b"X-Mock-Protocol: anthropic_messages\r\n"
        + f"Content-Length: {len(payload)}\r\n".encode()
        + b"Connection: close\r\n\r\n"
        + payload
    )
    client = socket.create_connection(("127.0.0.1", port), timeout=5)
    client.sendall(request)
    client.recv(200)
    client.shutdown(socket.SHUT_RDWR)
    client.close()

    deadline = time.time() + 4
    disconnected = False
    while time.time() < deadline:
        records = read_records(log)
        if records and records[-1].get("client_disconnected") is True:
            disconnected = True
            break
        time.sleep(0.1)
    assert disconnected, read_records(log)
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/stats", timeout=2) as response:
        stats = json.loads(response.read())
    assert stats["client_disconnects"] >= 1


def test_manual_model_override_header(gateway):
    port, log = gateway
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    body = json.dumps(
        {
            "model": "gpt-5",
            "stream": False,
            "input": "manual model",
        }
    )
    conn.request(
        "POST",
        "/v1/responses",
        body=body,
        headers={
            "Content-Type": "application/json",
            "X-Mock-Protocol": "openai_responses",
            "X-Mock-Requested-Model": "mock-fast",
        },
    )
    response = conn.getresponse()
    data = response.read()
    conn.close()
    assert response.status == 200
    assert json.loads(data)["model"] == "mock-fast"
    records = wait_records(log, 1)
    assert records[-1]["routed_model"] == "mock-fast"


def test_default_gateway_keeps_original_model_without_routing_headers(tmp_path):
    """POLICY-2 (ARCH §10): a direct gateway call without routing headers must
    observe (keep the original model), not auto-route by content difficulty.
    The heuristic is an explicit --route-heuristic test mode only."""
    port = free_port()
    log = tmp_path / "gateway-default.jsonl"
    proc = subprocess.Popen(
        [
            sys.executable,
            "-m",
            "gateway.mock_gateway",
            "--port",
            str(port),
            "--log",
            str(log),
            "--delay",
            "0.01",
        ],
        cwd=str(ROOT),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    try:
        wait_health(port)
        payload = {
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 16,
            "stream": False,
            "messages": [
                {"role": "user", "content": "Debug and prove a complex race condition step by step"}
            ],
        }
        response, data = post(port, "/v1/messages", payload, "anthropic_messages")
        assert response.status == 200
        body = json.loads(data)
        # No auto model selection: the original model comes back untouched.
        assert body["model"] == "claude-3-5-sonnet-20241022"
        records = wait_records(log, 1)
        assert records[-1]["routed_model"] == "claude-3-5-sonnet-20241022"
        assert records[-1]["route_mode"] == "keep"
        assert records[-1]["request_modified"] is False
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
