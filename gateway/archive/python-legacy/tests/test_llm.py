from capture.llm import (
    ANTHROPIC_MESSAGES,
    OPENAI_CHAT,
    OPENAI_RESPONSES,
    detect_protocol,
    extract_request_metadata,
    has_tool_result,
    is_supported_host,
    normalize_host,
    to_log_dict,
)


def test_normalize_host_and_protocol_detection():
    assert normalize_host("API.Anthropic.com:443") == "api.anthropic.com"
    assert detect_protocol("api.anthropic.com", "/v1/messages") == ANTHROPIC_MESSAGES
    assert detect_protocol("api.anthropic.com:443", "/v1/messages?beta=true") == ANTHROPIC_MESSAGES
    assert detect_protocol("api.anthropic.com", "/v1/messages/") == ANTHROPIC_MESSAGES
    assert detect_protocol("api.anthropic.com", "/v1/messages/count_tokens") is None
    assert detect_protocol("api.openai.com", "/v1/responses") == OPENAI_RESPONSES
    assert detect_protocol("api.openai.com", "/v1/chat/completions") == OPENAI_CHAT
    assert detect_protocol("chatgpt.com", "/backend-api/codex/responses?x=1") == OPENAI_RESPONSES
    assert detect_protocol("api.openai.com", "/v1/models") is None
    assert detect_protocol("example.com", "/v1/messages") is None
    assert detect_protocol("api.anthropic.com", "/v1/messages", method="GET") is None
    assert is_supported_host("api.openai.com")
    assert not is_supported_host("example.com")


def test_anthropic_metadata_and_privacy_log():
    payload = {
        "model": "claude-sonnet-4",
        "stream": True,
        "system": [{"type": "text", "text": "system prompt"}],
        "messages": [
            {"role": "user", "content": "hello"},
            {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "a reply"},
                    {"type": "tool_use", "id": "t", "name": "Bash", "input": {}},
                ],
            },
            {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "t", "content": "tool output"}
                ],
            },
        ],
        "tools": [{"name": "Bash"}, {"name": "Read"}],
    }
    meta = extract_request_metadata(ANTHROPIC_MESSAGES, payload)
    assert meta.model == "claude-sonnet-4"
    assert meta.stream is True
    assert meta.message_count == 3
    assert meta.system_chars == len("system prompt")
    assert meta.prompt_chars > 20
    assert meta.tool_count == 2
    assert meta.tool_names == ("Bash", "Read")
    assert has_tool_result(ANTHROPIC_MESSAGES, payload)
    logged = to_log_dict(meta)
    assert "text" not in logged
    assert logged["model"] == "claude-sonnet-4"


def test_openai_responses_metadata():
    payload = {
        "model": "gpt-5",
        "stream": True,
        "instructions": "be terse",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]},
            {"type": "function_call_output", "call_id": "c1", "output": "tool result"},
        ],
        "tools": [
            {"type": "function", "name": "exec_command"},
            {"type": "function", "function": {"name": "view_image"}},
        ],
    }
    meta = extract_request_metadata(OPENAI_RESPONSES, payload)
    assert meta.model == "gpt-5"
    assert meta.stream is True
    assert meta.message_count == 1
    assert meta.tool_count == 2
    assert meta.tool_names == ("exec_command", "view_image")
    assert meta.system_chars == len("be terse")
    assert has_tool_result(OPENAI_RESPONSES, payload)


def test_openai_chat_metadata():
    payload = {
        "model": "gpt-4o-mini",
        "stream": False,
        "messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "hello"},
            {"role": "tool", "tool_call_id": "c1", "content": "result"},
        ],
        "tools": [{"type": "function", "function": {"name": "get_weather"}}],
    }
    meta = extract_request_metadata(OPENAI_CHAT, payload)
    assert meta.model == "gpt-4o-mini"
    assert meta.stream is False
    assert meta.message_count == 3
    assert meta.tool_count == 1
    assert meta.tool_names == ("get_weather",)
    assert has_tool_result(OPENAI_CHAT, payload)
