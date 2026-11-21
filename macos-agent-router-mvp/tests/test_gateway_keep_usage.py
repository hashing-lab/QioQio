"""Stage 4: gateway keep/route modes, TTFT and usage estimation markers.

Runs the real mock gateway as a subprocess (same pattern as test_gateway.py)
and asserts:
  * keep mode answers with the ORIGINAL model and records request_modified=False
  * route mode (X-Mock-Requested-Model) rewrites and records the rule metadata
  * SSE responses record ttft_ms and usage marked quality=estimated
  * strategy/provider/rule metadata flows from the addon headers into the
    metadata-only log (never bodies/credentials)
  * usage parsing helpers map real upstream usage shapes (quality decided by
    the caller)
"""

import http.client
import json
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

from gateway.protocols import parse_usage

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
            "0.03",
            # Opt-in heuristic test mode: one test below asserts the explicit
            # difficulty-routing mode still works; the product path never
            # enables it (ARCH §10 / POLICY-2).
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


def post(port, path, payload, protocol, extra_headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    body = json.dumps(payload)
    headers = {"Content-Type": "application/json", "X-Mock-Protocol": protocol}
    headers.update(extra_headers or {})
    conn.request("POST", path, body=body, headers=headers)
    response = conn.getresponse()
    data = response.read()
    conn.close()
    return response, data


def read_records(log: Path):
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines() if line.strip()]


def wait_records(log: Path, count: int = 1, timeout: float = 3.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        records = read_records(log)
        if len(records) >= count:
            return records
        time.sleep(0.05)
    return read_records(log)


def test_keep_mode_answers_with_original_model(gateway):
    port, log = gateway
    payload = {
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 32,
        "stream": False,
        "messages": [{"role": "user", "content": "hello"}],
    }
    response, data = post(
        port,
        "/v1/messages",
        payload,
        "anthropic_messages",
        {"X-Mock-Route-Mode": "keep", "X-Mock-Strategy": "keep", "X-Mock-Rule-Id": "default"},
    )
    assert response.status == 200
    body = json.loads(data)
    # keep: original model preserved in the protocol answer, not rewritten
    assert body["model"] == "claude-3-5-sonnet-20241022"
    assert response.getheader("x-mock-route") == "claude-3-5-sonnet-20241022"
    records = wait_records(log, 1)
    record = records[-1]
    assert record["route_mode"] == "keep"
    assert record["request_modified"] is False
    assert record["strategy"] == "keep"
    assert record["selected_rule_id"] == "default"
    assert record["routed_model"] == "claude-3-5-sonnet-20241022"
    assert record["usage_quality"] == "estimated"
    assert record["usage_method"]


def test_route_mode_rewrites_and_records_provider(gateway):
    port, log = gateway
    payload = {"model": "gpt-4o", "stream": False, "input": "route me"}
    response, data = post(
        port,
        "/v1/responses",
        payload,
        "openai_responses",
        {
            "X-Mock-Route-Mode": "route",
            "X-Mock-Requested-Model": "mock-strong",
            "X-Mock-Provider": "mock",
            "X-Mock-Strategy": "route",
            "X-Mock-Rule-Id": "rule-123",
        },
    )
    assert response.status == 200
    assert json.loads(data)["model"] == "mock-strong"
    records = wait_records(log, 1)
    record = records[-1]
    assert record["route_mode"] == "route"
    assert record["request_modified"] is True
    assert record["provider"] == "mock"
    assert record["selected_rule_id"] == "rule-123"
    assert record["routed_model"] == "mock-strong"


def test_heuristic_route_still_works_without_headers(gateway):
    """Explicit --route-heuristic test mode: no routing headers -> the
    complexity heuristic decides (opt-in only; the product path keeps the
    original model instead — see test_gateway.py POLICY-2 test)."""
    port, log = gateway
    payload = {
        "model": "claude-3-5-haiku",
        "max_tokens": 32,
        "stream": False,
        "messages": [{"role": "user", "content": "hi"}],
    }
    response, data = post(port, "/v1/messages", payload, "anthropic_messages")
    assert response.status == 200
    assert json.loads(data)["model"] == "mock-fast"
    records = wait_records(log, 1)
    assert records[-1]["route_mode"] == "heuristic"
    assert records[-1]["request_modified"] is True


def test_sse_records_ttft_and_estimated_usage(gateway):
    port, log = gateway
    payload = {
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 64,
        "stream": True,
        "messages": [{"role": "user", "content": "stream please"}],
    }
    response, data = post(
        port,
        "/v1/messages",
        payload,
        "anthropic_messages",
        {"X-Mock-Route-Mode": "keep"},
    )
    assert response.status == 200
    assert "text/event-stream" in response.getheader("content-type")
    records = wait_records(log, 1)
    record = records[-1]
    assert record["stream"] is True
    assert isinstance(record.get("ttft_ms"), (int, float))
    assert record["ttft_ms"] >= 0
    assert record["usage_quality"] == "estimated"
    # keep stream keeps the original model in the SSE message_start too
    text = data.decode("utf-8")
    assert "claude-3-5-sonnet-20241022" in text


def test_non_stream_records_ttft_and_usage_keys(gateway):
    port, log = gateway
    payload = {"model": "gpt-4o-mini", "stream": False, "input": "hi"}
    response, _ = post(port, "/v1/responses", payload, "openai_responses")
    assert response.status == 200
    records = wait_records(log, 1)
    record = records[-1]
    assert isinstance(record.get("ttft_ms"), (int, float))
    assert record["tokens_in"] >= 1
    assert record["tokens_out"] >= 1
    assert record["usage_quality"] == "estimated"


def test_metadata_log_stays_free_of_prompt_and_credentials(gateway):
    port, log = gateway
    payload = {
        "model": "claude-3-5-sonnet",
        "max_tokens": 32,
        "stream": False,
        "system": "SECRET-SYSTEM-PROMPT-CONTENT",
        "messages": [{"role": "user", "content": "SECRET-USER-PROMPT-CONTENT"}],
    }
    response, _ = post(
        port,
        "/v1/messages",
        payload,
        "anthropic_messages",
        {"Authorization": "Bearer sk-super-secret", "X-Api-Key": "sk-api-key-secret"},
    )
    assert response.status == 200
    records = wait_records(log, 1)
    blob = json.dumps(records)
    assert "SECRET-SYSTEM-PROMPT-CONTENT" not in blob
    assert "SECRET-USER-PROMPT-CONTENT" not in blob
    assert "sk-super-secret" not in blob
    assert "sk-api-key-secret" not in blob


# -- WebSocket keep mode (transparent WS, no HTTP downgrade) --------------------


def test_websocket_keep_mode_preserves_original_model(tmp_path):
    """The native Responses WS path must honour keep as well as route."""
    from tests.ws_client import WSClient

    port = free_port()
    log = tmp_path / "ws-keep.jsonl"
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
            "0.002",
        ],
        cwd=str(ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    wait_health(port)
    try:
        client = WSClient(port=port, extra_headers={"X-Mock-Route-Mode": "keep"})
        client.send_json(
            {
                "type": "response.create",
                "model": "gpt-5-pro-original",
                "stream": True,
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "ws keep"}],
                    }
                ],
                "tools": [],
            }
        )
        completed, events = client.recv_until("response.completed")
        assert completed["response"]["status"] == "completed"
        deltas = "".join(
            event.get("delta", "") for event in events if event["type"] == "response.output_text.delta"
        )
        assert "AGENT_ROUTER_WS_MOCK_OK" in deltas
        assert "[gpt-5-pro-original]" in deltas  # original model preserved
        client.close()
        deadline = time.time() + 3
        entries = []
        while time.time() < deadline:
            entries = [r for r in read_records(log) if r.get("event") == "websocket_request"]
            if entries:
                break
            time.sleep(0.05)
        assert entries and entries[-1]["original_model"] == "gpt-5-pro-original"
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)


# -- usage parsing helpers (real upstream shapes) -------------------------------


def test_parse_usage_anthropic():
    payload = {
        "usage": {
            "input_tokens": 120,
            "output_tokens": 45,
            "cache_creation_input_tokens": 10,
            "cache_read_input_tokens": 200,
        }
    }
    assert parse_usage("anthropic_messages", payload) == {
        "tokens_in": 120,
        "tokens_out": 45,
        "tokens_cached": 210,
    }


def test_parse_usage_openai_chat_cached():
    payload = {
        "usage": {
            "prompt_tokens": 300,
            "completion_tokens": 50,
            "total_tokens": 350,
            "prompt_tokens_details": {"cached_tokens": 128},
        }
    }
    assert parse_usage("openai_chat", payload) == {
        "tokens_in": 300,
        "tokens_out": 50,
        "tokens_cached": 128,
    }


def test_parse_usage_openai_responses():
    payload = {
        "usage": {
            "input_tokens": 90,
            "output_tokens": 30,
            "total_tokens": 120,
            "input_tokens_details": {"cached_tokens": 40},
        }
    }
    assert parse_usage("openai_responses", payload) == {
        "tokens_in": 90,
        "tokens_out": 30,
        "tokens_cached": 40,
    }


def test_parse_usage_absent_returns_none():
    assert parse_usage("openai_chat", {"choices": []}) is None
    assert parse_usage("openai_chat", {}) is None
    assert parse_usage("gemini", {"usage": {"input_tokens": 1}}) is None
