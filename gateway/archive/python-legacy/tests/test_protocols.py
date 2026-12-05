import json

from capture.llm import ANTHROPIC_MESSAGES, OPENAI_CHAT, OPENAI_RESPONSES, RequestMetadata
from gateway.protocols import (
    build_non_stream_response,
    build_sse_events,
    make_tool_call,
    mock_text,
    response_headers,
    sse,
)
from gateway.routing import RouteDecision


def meta(protocol, *, tools=(), text="hello", model="test-model"):
    return RequestMetadata(
        protocol=protocol,
        model=model,
        stream=True,
        message_count=1,
        prompt_chars=len(text),
        tool_count=len(tools),
        tool_names=tuple(tools),
        text=text,
    )


def decision(model="mock-fast", score=0.0):
    return RouteDecision(model=model, score=score, reason="test")


def parse_sse(blob: bytes):
    events = []
    for block in blob.decode("utf-8").split("\n\n"):
        if not block.strip():
            continue
        event = None
        data_lines = []
        for line in block.splitlines():
            if line.startswith("event: "):
                event = line[len("event: ") :]
            elif line.startswith("data: "):
                data_lines.append(line[len("data: ") :])
        raw = "\n".join(data_lines)
        try:
            data = json.loads(raw)
        except json.JSONDecodeError:
            data = raw
        events.append((event, data))
    return events


def test_anthropic_non_stream_text():
    body = build_non_stream_response(
        ANTHROPIC_MESSAGES, decision(), meta(ANTHROPIC_MESSAGES), None
    )
    assert body["type"] == "message"
    assert body["model"] == "mock-fast"
    assert body["content"][0]["type"] == "text"
    assert "AGENT_ROUTER_MOCK_OK" in body["content"][0]["text"]
    assert body["stop_reason"] == "end_turn"
    assert "usage" in body


def test_openai_chat_non_stream_text():
    body = build_non_stream_response(OPENAI_CHAT, decision(), meta(OPENAI_CHAT), None)
    assert body["object"] == "chat.completion"
    assert body["choices"][0]["message"]["role"] == "assistant"
    assert "AGENT_ROUTER_MOCK_OK" in body["choices"][0]["message"]["content"]
    assert body["choices"][0]["finish_reason"] == "stop"


def test_openai_responses_non_stream_text():
    body = build_non_stream_response(
        OPENAI_RESPONSES, decision(), meta(OPENAI_RESPONSES), None
    )
    assert body["object"] == "response"
    assert body["status"] == "completed"
    assert body["output"][0]["type"] == "message"
    assert "AGENT_ROUTER_MOCK_OK" in body["output"][0]["content"][0]["text"]
    assert body["usage"]["total_tokens"] > 0


def test_anthropic_sse_sequence():
    events = parse_sse(b"".join(build_sse_events(
        ANTHROPIC_MESSAGES, decision("mock-strong", 0.7), meta(ANTHROPIC_MESSAGES), None
    )))
    names = [event for event, _ in events]
    assert names[0] == "message_start"
    assert "content_block_delta" in names
    assert "message_delta" in names
    assert names[-1] == "message_stop"
    text = "".join(
        data["delta"]["text"]
        for event, data in events
        if event == "content_block_delta" and data["delta"]["type"] == "text_delta"
    )
    assert "AGENT_ROUTER_MOCK_OK" in text


def test_chat_sse_sequence_has_done():
    events = parse_sse(b"".join(build_sse_events(
        OPENAI_CHAT, decision(), meta(OPENAI_CHAT), None
    )))
    assert events[-1] == (None, "[DONE]")
    text = "".join(
        data["choices"][0]["delta"].get("content", "")
        for event, data in events
        if event is None and isinstance(data, dict)
    )
    assert "AGENT_ROUTER_MOCK_OK" in text


def test_responses_sse_sequence():
    events = parse_sse(b"".join(build_sse_events(
        OPENAI_RESPONSES, decision(), meta(OPENAI_RESPONSES), None
    )))
    names = [event for event, _ in events]
    assert names[0] == "response.created"
    assert "response.output_text.delta" in names
    assert "response.output_item.done" in names
    assert names[-1] == "response.completed"
    completed = events[-1][1]["response"]
    assert completed["status"] == "completed"
    assert completed["output"][0]["type"] == "message"


def test_tool_call_force_and_tool_result_guard():
    m = meta(OPENAI_RESPONSES, tools=("exec_command", "view_image"))
    payload = {"input": [{"type": "message", "content": "do it"}], "tools": []}
    call = make_tool_call(m, payload, "force")
    assert call is not None
    assert call.name == "exec_command"
    assert "cmd" in call.arguments

    payload_with_result = {
        "input": [{"type": "function_call_output", "call_id": "c1", "output": "ok"}],
        "tools": [],
    }
    assert make_tool_call(m, payload_with_result, "force") is None


def test_anthropic_tool_call_non_stream_and_sse():
    m = meta(ANTHROPIC_MESSAGES, tools=("Bash", "Read"))
    payload = {"messages": [{"role": "user", "content": "run"}], "tools": []}
    call = make_tool_call(m, payload, "force")
    assert call is not None and call.name == "Bash"
    body = build_non_stream_response(ANTHROPIC_MESSAGES, decision(), m, call)
    assert body["content"][0]["type"] == "tool_use"
    assert body["stop_reason"] == "tool_use"
    events = parse_sse(b"".join(build_sse_events(ANTHROPIC_MESSAGES, decision(), m, call)))
    names = [event for event, _ in events]
    assert "content_block_start" in names
    assert events[-1][0] == "message_stop"


def test_sse_raw_done_and_headers():
    assert sse(None, "[DONE]") == b"data: [DONE]\n\n"
    headers = response_headers(decision("mock-strong", 0.9), meta(OPENAI_RESPONSES, model="gpt-5"))
    assert headers["X-Mock-Route"] == "mock-strong"
    assert headers["X-Mock-Original-Model"] == "gpt-5"


def test_mock_text_contains_marker():
    text = mock_text(decision(), meta(OPENAI_CHAT))
    assert "AGENT_ROUTER_MOCK_OK" in text
    assert "mock-fast" in text
