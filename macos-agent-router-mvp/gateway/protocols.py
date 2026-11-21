"""Protocol-compatible mock responses for Anthropic and OpenAI clients.

The goal is not to emulate every provider feature.  The goal is to return a
response that the real client can parse while proving that the response was
generated locally and routed to a different mock model.

Supported:
  * Anthropic Messages API (JSON + SSE, text + one tool_use block)
  * OpenAI Chat Completions API (JSON + SSE, text + tool_calls)
  * OpenAI Responses API used by Codex (JSON + SSE, text + function_call)
"""

from __future__ import annotations

import json
import secrets
import time
from dataclasses import dataclass
from typing import Any, Iterable

from capture.llm import (
    ANTHROPIC_MESSAGES,
    OPENAI_CHAT,
    OPENAI_RESPONSES,
    RequestMetadata,
    has_tool_result,
)
from gateway.routing import RouteDecision

MOCK_MARKER = "AGENT_ROUTER_MOCK_OK"
WS_MOCK_MARKER = "AGENT_ROUTER_WS_MOCK_OK"
WS_TOOL_COMMAND = "echo AGENT_ROUTER_WS_TOOL_OK"


@dataclass(frozen=True)
class ToolCall:
    name: str
    arguments: dict[str, Any]
    call_id: str
    item_id: str


def _id(prefix: str) -> str:
    return prefix + secrets.token_hex(12)


def estimate_tokens(chars: int) -> int:
    return max(1, (chars + 3) // 4) if chars else 0


def parse_usage(protocol: str, payload: dict[str, Any]) -> dict[str, int] | None:
    """Parse real upstream usage from a response payload (metadata only).

    Returns ``{"tokens_in", "tokens_out", "tokens_cached"}`` using the
    protocol's genuine usage schema, or ``None`` when the payload carries no
    usage at all.  Callers must label the result (``quality``) themselves:
    values parsed here are upstream-reported for passthrough responses, and
    gateway-estimated for locally generated ones.
    """

    if not isinstance(payload, dict):
        return None
    usage = payload.get("usage")
    if not isinstance(usage, dict):
        # Anthropic SSE message_start carries usage inside message; OpenAI
        # chat chunks may carry it on the chunk itself.
        message = payload.get("message")
        if isinstance(message, dict) and isinstance(message.get("usage"), dict):
            usage = message["usage"]
        else:
            return None

    def _int(value: Any) -> int:
        try:
            return max(0, int(value))
        except (TypeError, ValueError):
            return 0

    if protocol == ANTHROPIC_MESSAGES:
        cached = _int(usage.get("cache_read_input_tokens")) + _int(
            usage.get("cache_creation_input_tokens")
        )
        return {
            "tokens_in": _int(usage.get("input_tokens")),
            "tokens_out": _int(usage.get("output_tokens")),
            "tokens_cached": cached,
        }
    if protocol == OPENAI_CHAT:
        details = usage.get("prompt_tokens_details")
        cached = _int(details.get("cached_tokens")) if isinstance(details, dict) else 0
        return {
            "tokens_in": _int(usage.get("prompt_tokens")),
            "tokens_out": _int(usage.get("completion_tokens")),
            "tokens_cached": cached,
        }
    if protocol == OPENAI_RESPONSES:
        details = usage.get("input_tokens_details")
        cached = _int(details.get("cached_tokens")) if isinstance(details, dict) else 0
        return {
            "tokens_in": _int(usage.get("input_tokens")),
            "tokens_out": _int(usage.get("output_tokens")),
            "tokens_cached": cached,
        }
    return None


def _header_value(value: Any) -> str:
    text = str(value or "")
    return "".join(ch for ch in text if 32 <= ord(ch) < 127)[:200]


def _chunk_text(text: str, size: int = 28) -> list[str]:
    if not text:
        return [""]
    return [text[i : i + size] for i in range(0, len(text), size)]


def mock_text(decision: RouteDecision, meta: RequestMetadata, marker: str = MOCK_MARKER) -> str:
    kind = "short/simple" if decision.model == "mock-fast" else "complex"
    original = meta.model or "unknown"
    return (
        f"[{decision.model}] {marker}: this response was produced by the "
        f"local agent-router mock gateway, not by the upstream provider. "
        f"Original model={original}; classified as {kind}; "
        f"route_score={decision.score:.3f}; signals={decision.reason}."
    )


def make_tool_call(
    meta: RequestMetadata,
    payload: dict[str, Any],
    mode: str = "off",
    command: str = "echo AGENT_ROUTER_TOOL_OK",
) -> ToolCall | None:
    """Return a safe, deterministic tool call when explicitly requested.

    mode=off   never return a tool call
    mode=auto  only when the prompt contains a test marker (MOCK_TOOL/USE_TOOL)
    mode=force return a tool call whenever the client offered at least one tool
    """

    mode = (mode or "off").lower()
    if mode == "off" or not meta.tool_names:
        return None
    if has_tool_result(meta.protocol, payload):
        return None
    if mode == "auto" and not any(
        marker in meta.text.upper() for marker in ("MOCK_TOOL", "USE_TOOL", "TOOL_CALL")
    ):
        return None

    names = list(meta.tool_names)
    preferred = ("bash", "shell", "exec_command", "read", "read_file")
    chosen = names[0]
    for want in preferred:
        for name in names:
            if name.lower() == want:
                chosen = name
                break
        else:
            continue
        break

    lower = chosen.lower()
    if lower == "bash":
        arguments: dict[str, Any] = {"command": command}
    elif lower == "shell":
        arguments = {"command": ["echo", command.removeprefix("echo ")]}
    elif lower == "exec_command":
        arguments = {"cmd": command}
    elif lower in ("read", "read_file"):
        arguments = {"file_path": "/etc/hosts"}
    else:
        arguments = {}

    call_id = _id("call_mock_")
    return ToolCall(
        name=chosen,
        arguments=arguments,
        call_id=call_id,
        item_id=_id("fc_mock_"),
    )


def response_headers(decision: RouteDecision, meta: RequestMetadata) -> dict[str, str]:
    return {
        "X-Mock-Route": _header_value(decision.model),
        "X-Mock-Model": _header_value(decision.model),
        "X-Mock-Original-Model": _header_value(meta.model or "unknown"),
        "X-Mock-Score": f"{decision.score:.3f}",
    }


def build_non_stream_response(
    protocol: str,
    decision: RouteDecision,
    meta: RequestMetadata,
    tool_call: ToolCall | None = None,
) -> dict[str, Any]:
    text = "" if tool_call else mock_text(decision, meta)
    input_tokens = estimate_tokens(meta.prompt_chars)
    output_tokens = estimate_tokens(len(text) + (len(json.dumps(tool_call.arguments)) if tool_call else 0))
    now = int(time.time())

    if protocol == ANTHROPIC_MESSAGES:
        if tool_call:
            content: list[dict[str, Any]] = [
                {
                    "type": "tool_use",
                    "id": tool_call.call_id,
                    "name": tool_call.name,
                    "input": tool_call.arguments,
                }
            ]
            stop_reason = "tool_use"
        else:
            content = [{"type": "text", "text": text}]
            stop_reason = "end_turn"
        return {
            "id": _id("msg_mock_"),
            "type": "message",
            "role": "assistant",
            "model": decision.model,
            "content": content,
            "stop_reason": stop_reason,
            "stop_sequence": None,
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
            },
        }

    if protocol == OPENAI_CHAT:
        if tool_call:
            message: dict[str, Any] = {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": tool_call.call_id,
                        "type": "function",
                        "function": {
                            "name": tool_call.name,
                            "arguments": json.dumps(tool_call.arguments, separators=(",", ":")),
                        },
                    }
                ],
            }
            finish_reason = "tool_calls"
        else:
            message = {"role": "assistant", "content": text}
            finish_reason = "stop"
        return {
            "id": _id("chatcmpl-mock-"),
            "object": "chat.completion",
            "created": now,
            "model": decision.model,
            "choices": [
                {
                    "index": 0,
                    "message": message,
                    "logprobs": None,
                    "finish_reason": finish_reason,
                }
            ],
            "usage": {
                "prompt_tokens": input_tokens,
                "completion_tokens": output_tokens,
                "total_tokens": input_tokens + output_tokens,
            },
            "system_fingerprint": "agent-router-mock",
        }

    if protocol == OPENAI_RESPONSES:
        output: list[dict[str, Any]] = []
        if tool_call:
            output.append(
                {
                    "id": tool_call.item_id,
                    "type": "function_call",
                    "status": "completed",
                    "call_id": tool_call.call_id,
                    "name": tool_call.name,
                    "arguments": json.dumps(tool_call.arguments, separators=(",", ":")),
                }
            )
        else:
            output.append(
                {
                    "id": _id("msg_mock_"),
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [
                        {"type": "output_text", "text": text, "annotations": []}
                    ],
                }
            )
        return {
            "id": _id("resp_mock_"),
            "object": "response",
            "created_at": now,
            "status": "completed",
            "error": None,
            "incomplete_details": None,
            "instructions": None,
            "max_output_tokens": None,
            "model": decision.model,
            "output": output,
            "parallel_tool_calls": True,
            "previous_response_id": None,
            "reasoning": None,
            "store": False,
            "temperature": 1.0,
            "text": {"format": {"type": "text"}},
            "tool_choice": "auto",
            "tools": [],
            "top_p": 1.0,
            "truncation": "disabled",
            "usage": {
                "input_tokens": input_tokens,
                "input_tokens_details": {"cached_tokens": 0},
                "output_tokens": output_tokens,
                "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": input_tokens + output_tokens,
            },
            "user": None,
            "metadata": {},
        }

    raise ValueError(f"unsupported protocol: {protocol}")


def sse(event: str | None, data: Any) -> bytes:
    payload = data if isinstance(data, str) else json.dumps(data, separators=(",", ":"), ensure_ascii=False)
    prefix = f"event: {event}\n" if event else ""
    return (prefix + f"data: {payload}\n\n").encode("utf-8")


def build_responses_event_objects(
    decision: RouteDecision,
    meta: RequestMetadata,
    tool_call: ToolCall | None = None,
    marker: str = MOCK_MARKER,
) -> list[dict[str, Any]]:
    """Build the Responses API event sequence used by both SSE and WebSocket.

    Codex 0.171.0 parses the JSON object in each SSE ``data:`` line and, for
    its native WebSocket transport, the JSON object in each text frame.  The
    objects are identical; only the framing differs.
    """

    text = "" if tool_call else mock_text(decision, meta, marker=marker)
    input_tokens = estimate_tokens(meta.prompt_chars)
    output_tokens = estimate_tokens(
        len(text) + (len(json.dumps(tool_call.arguments)) if tool_call else 0)
    )
    now = int(time.time())
    response_id = _id("resp_mock_")
    created = {
        "id": response_id,
        "object": "response",
        "created_at": now,
        "status": "in_progress",
        "model": decision.model,
        "output": [],
    }
    events: list[dict[str, Any]] = []

    def ev(event: str, data: dict[str, Any]) -> None:
        events.append({"type": event, "sequence_number": len(events) + 1, **data})

    ev("response.created", {"response": created})
    ev("response.in_progress", {"response": created})

    if tool_call:
        item = {
            "id": tool_call.item_id,
            "type": "function_call",
            "status": "in_progress",
            "call_id": tool_call.call_id,
            "name": tool_call.name,
            "arguments": "",
        }
        ev("response.output_item.added", {"output_index": 0, "item": item})
        args = json.dumps(tool_call.arguments, separators=(",", ":"))
        for chunk in _chunk_text(args, 16):
            ev(
                "response.function_call_arguments.delta",
                {
                    "item_id": tool_call.item_id,
                    "output_index": 0,
                    "delta": chunk,
                },
            )
        ev(
            "response.function_call_arguments.done",
            {
                "item_id": tool_call.item_id,
                "output_index": 0,
                "arguments": args,
            },
        )
        done_item = dict(item, status="completed", arguments=args)
        ev("response.output_item.done", {"output_index": 0, "item": done_item})
        output = [done_item]
    else:
        item_id = _id("msg_mock_")
        item = {
            "id": item_id,
            "type": "message",
            "status": "in_progress",
            "role": "assistant",
            "content": [],
        }
        ev("response.output_item.added", {"output_index": 0, "item": item})
        part = {"type": "output_text", "text": "", "annotations": []}
        ev(
            "response.content_part.added",
            {
                "item_id": item_id,
                "output_index": 0,
                "content_index": 0,
                "part": part,
            },
        )
        for chunk in _chunk_text(text):
            ev(
                "response.output_text.delta",
                {
                    "item_id": item_id,
                    "output_index": 0,
                    "content_index": 0,
                    "delta": chunk,
                },
            )
        ev(
            "response.output_text.done",
            {
                "item_id": item_id,
                "output_index": 0,
                "content_index": 0,
                "text": text,
            },
        )
        part = {"type": "output_text", "text": text, "annotations": []}
        ev(
            "response.content_part.done",
            {
                "item_id": item_id,
                "output_index": 0,
                "content_index": 0,
                "part": part,
            },
        )
        done_item = {
            "id": item_id,
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [part],
        }
        ev("response.output_item.done", {"output_index": 0, "item": done_item})
        output = [done_item]

    completed = {
        "id": response_id,
        "object": "response",
        "created_at": now,
        "status": "completed",
        "error": None,
        "incomplete_details": None,
        "instructions": None,
        "max_output_tokens": None,
        "model": decision.model,
        "output": output,
        "parallel_tool_calls": True,
        "previous_response_id": None,
        "reasoning": None,
        "store": False,
        "temperature": 1.0,
        "text": {"format": {"type": "text"}},
        "tool_choice": "auto",
        "tools": [],
        "top_p": 1.0,
        "truncation": "disabled",
        "end_turn": True,
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": output_tokens,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": input_tokens + output_tokens,
        },
        "user": None,
        "metadata": {},
    }
    ev("response.completed", {"response": completed})
    return events


def build_responses_warmup_events() -> list[dict[str, Any]]:
    """Response for Codex's ``response.create`` with ``generate: false``.

    Codex opens the socket with a warmup request before the first user turn.
    Its own mock server answers with only ``response.created`` and
    ``response.completed``; the id becomes the next turn's
    ``previous_response_id``.
    """

    response_id = _id("resp_ws_warm_")
    return [
        {
            "type": "response.created",
            "sequence_number": 1,
            "response": {
                "id": response_id,
                "object": "response",
                "status": "in_progress",
                "output": [],
            },
        },
        {
            "type": "response.completed",
            "sequence_number": 2,
            "response": {
                "id": response_id,
                "object": "response",
                "status": "completed",
                "output": [],
                "end_turn": True,
                "usage": {
                    "input_tokens": 0,
                    "input_tokens_details": {"cached_tokens": 0},
                    "output_tokens": 0,
                    "output_tokens_details": {"reasoning_tokens": 0},
                    "total_tokens": 0,
                },
            },
        },
    ]


def build_responses_ws_events(
    decision: RouteDecision,
    meta: RequestMetadata,
    tool_call: ToolCall | None = None,
) -> list[dict[str, Any]]:
    """WebSocket text-frame payloads for a Responses API turn."""

    return build_responses_event_objects(decision, meta, tool_call, marker=WS_MOCK_MARKER)


def build_sse_events(
    protocol: str,
    decision: RouteDecision,
    meta: RequestMetadata,
    tool_call: ToolCall | None = None,
) -> Iterable[bytes]:
    text = "" if tool_call else mock_text(decision, meta)
    input_tokens = estimate_tokens(meta.prompt_chars)
    output_tokens = estimate_tokens(len(text) + (len(json.dumps(tool_call.arguments)) if tool_call else 0))
    now = int(time.time())

    if protocol == ANTHROPIC_MESSAGES:
        message_id = _id("msg_mock_")
        yield sse(
            "message_start",
            {
                "type": "message_start",
                "message": {
                    "id": message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": decision.model,
                    "content": [],
                    "stop_reason": None,
                    "stop_sequence": None,
                    "usage": {"input_tokens": input_tokens, "output_tokens": 0},
                },
            },
        )
        yield sse("ping", {"type": "ping"})
        if tool_call:
            yield sse(
                "content_block_start",
                {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {
                        "type": "tool_use",
                        "id": tool_call.call_id,
                        "name": tool_call.name,
                        "input": {},
                    },
                },
            )
            yield sse(
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": json.dumps(tool_call.arguments, separators=(",", ":")),
                    },
                },
            )
            yield sse("content_block_stop", {"type": "content_block_stop", "index": 0})
            stop_reason = "tool_use"
        else:
            yield sse(
                "content_block_start",
                {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "text", "text": ""},
                },
            )
            for chunk in _chunk_text(text):
                yield sse(
                    "content_block_delta",
                    {
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": {"type": "text_delta", "text": chunk},
                    },
                )
            yield sse("content_block_stop", {"type": "content_block_stop", "index": 0})
            stop_reason = "end_turn"
        yield sse(
            "message_delta",
            {
                "type": "message_delta",
                "delta": {"stop_reason": stop_reason, "stop_sequence": None},
                "usage": {"output_tokens": output_tokens},
            },
        )
        yield sse("message_stop", {"type": "message_stop"})
        return

    if protocol == OPENAI_CHAT:
        completion_id = _id("chatcmpl-mock-")
        base = {
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": now,
            "model": decision.model,
            "system_fingerprint": "agent-router-mock",
        }
        if tool_call:
            yield sse(
                None,
                {
                    **base,
                    "choices": [
                        {
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "content": None,
                                "tool_calls": [
                                    {
                                        "index": 0,
                                        "id": tool_call.call_id,
                                        "type": "function",
                                        "function": {"name": tool_call.name, "arguments": ""},
                                    }
                                ],
                            },
                            "logprobs": None,
                            "finish_reason": None,
                        }
                    ],
                },
            )
            args = json.dumps(tool_call.arguments, separators=(",", ":"))
            for chunk in _chunk_text(args, 16):
                yield sse(
                    None,
                    {
                        **base,
                        "choices": [
                            {
                                "index": 0,
                                "delta": {
                                    "tool_calls": [
                                        {"index": 0, "function": {"arguments": chunk}}
                                    ]
                                },
                                "logprobs": None,
                                "finish_reason": None,
                            }
                        ],
                    },
                )
            finish_reason = "tool_calls"
        else:
            yield sse(
                None,
                {
                    **base,
                    "choices": [
                        {
                            "index": 0,
                            "delta": {"role": "assistant", "content": ""},
                            "logprobs": None,
                            "finish_reason": None,
                        }
                    ],
                },
            )
            for chunk in _chunk_text(text):
                yield sse(
                    None,
                    {
                        **base,
                        "choices": [
                            {
                                "index": 0,
                                "delta": {"content": chunk},
                                "logprobs": None,
                                "finish_reason": None,
                            }
                        ],
                    },
                )
            finish_reason = "stop"
        yield sse(
            None,
            {
                **base,
                "choices": [
                    {
                        "index": 0,
                        "delta": {},
                        "logprobs": None,
                        "finish_reason": finish_reason,
                    }
                ],
            },
        )
        yield sse(None, "[DONE]")
        return

    if protocol == OPENAI_RESPONSES:
        for event in build_responses_event_objects(decision, meta, tool_call):
            yield sse(event["type"], event)
        return

    raise ValueError(f"unsupported protocol: {protocol}")
