from capture.llm import RequestMetadata
from gateway.routing import decide


def meta(text="", *, model="", tools=(), messages=1, stream=False, protocol="anthropic_messages"):
    return RequestMetadata(
        protocol=protocol,
        model=model,
        stream=stream,
        message_count=messages,
        prompt_chars=len(text),
        tool_count=len(tools),
        tool_names=tuple(tools),
        text=text,
        has_code="```" in text,
    )


def test_short_request_routes_fast():
    decision = decide(meta("hello", model="claude-3-5-haiku"))
    assert decision.model == "mock-fast"
    assert decision.score < 0.5


def test_long_and_complex_request_routes_strong():
    text = (
        "Please debug this complex race condition step by step, analyze the root cause, "
        "prove the fix, and explain the trade-offs. " + ("details " * 200)
    )
    decision = decide(meta(text, model="claude-opus"))
    assert decision.model == "mock-strong"
    assert decision.score >= 0.5
    assert "complex:" in decision.reason


def test_tools_alone_do_not_force_strong():
    decision = decide(meta("hello", tools=("Bash", "Read", "Edit")))
    assert decision.model == "mock-fast"


def test_model_hint_and_determinism():
    m = meta("hello", model="gpt-5")
    first = decide(m)
    second = decide(m)
    assert first == second
    assert first.score == 0.15
    assert first.model == "mock-fast"
