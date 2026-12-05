"""LLM endpoint detection and privacy-preserving request metadata extraction.

This module intentionally has no mitmproxy dependency.  The same code is used
by the capture addon and by the local mock gateway, and can be unit-tested with
plain CPython.

Only metadata is extracted for routing/logging.  The prompt text is kept in
memory for the duration of a request so that the simple complexity heuristic
can run; it is never written to logs by this module.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any
from urllib.parse import urlsplit

ANTHROPIC_MESSAGES = "anthropic_messages"
OPENAI_RESPONSES = "openai_responses"
OPENAI_CHAT = "openai_chat"

PROTOCOLS = frozenset({ANTHROPIC_MESSAGES, OPENAI_RESPONSES, OPENAI_CHAT})

# Hosts whose traffic is eligible for interception.  This list is deliberately
# small: the local capture extension filters by process, not by host, so the
# addon must not turn into a global TLS interceptor.
SUPPORTED_HOSTS = (
    "api.anthropic.com",
    "api.openai.com",
    "chatgpt.com",
)

MAX_ROUTING_TEXT = 200_000


@dataclass(frozen=True)
class RequestMetadata:
    """Non-secret facts about an LLM request."""

    protocol: str
    model: str = ""
    stream: bool = False
    message_count: int = 0
    prompt_chars: int = 0
    system_chars: int = 0
    tool_count: int = 0
    tool_names: tuple[str, ...] = ()
    text: str = ""
    has_code: bool = False

    def routing_text(self) -> str:
        return self.text[:MAX_ROUTING_TEXT]


def normalize_host(host: str | None) -> str:
    """Return a lower-case hostname without port, safely handling IPv6."""
    if not host:
        return ""
    value = host.strip()
    if value.startswith("["):
        end = value.find("]")
        if end != -1:
            return value[1:end].lower().rstrip(".")
    try:
        parsed = urlsplit("//" + value)
        if parsed.hostname:
            return parsed.hostname.lower().rstrip(".")
    except ValueError:
        pass
    return value.split(":", 1)[0].lower().rstrip(".")


def normalize_path(path: str | None) -> str:
    if not path:
        return "/"
    value = urlsplit(path).path if "?" in path or "#" in path else path
    value = value.split("?", 1)[0].split("#", 1)[0]
    value = value.rstrip("/")
    return value or "/"


def detect_protocol(host: str | None, path: str | None, method: str = "POST") -> str | None:
    """Map an HTTP request to one of the supported LLM protocols.

    Only completion endpoints are matched.  OAuth/token/model-list/preflight
    endpoints are intentionally not treated as LLM completions and are left
    untouched (or handled by the agent's normal authentication path).
    """

    if method.upper() != "POST":
        return None
    h = normalize_host(host)
    p = normalize_path(path)

    if h == "api.anthropic.com" and p == "/v1/messages":
        return ANTHROPIC_MESSAGES
    if h == "api.openai.com" and p == "/v1/responses":
        return OPENAI_RESPONSES
    if h == "api.openai.com" and p == "/v1/chat/completions":
        return OPENAI_CHAT
    if h == "chatgpt.com" and p == "/backend-api/codex/responses":
        return OPENAI_RESPONSES
    return None


def _collector_add_text(collector: list[str], state: dict[str, int], value: Any, *, limit: int) -> None:
    if value is None:
        return
    if isinstance(value, str):
        state["total"] += len(value)
        if state["kept"] < limit:
            chunk = value[: limit - state["kept"]]
            collector.append(chunk)
            state["kept"] += len(chunk)
        return
    if isinstance(value, (list, tuple)):
        for item in value:
            _collector_add_text(collector, state, item, limit=limit)
        return
    if isinstance(value, dict):
        # Common text-bearing shapes in Anthropic/OpenAI payloads.
        for key in ("text", "content", "output", "summary"):
            if key in value:
                _collector_add_text(collector, state, value[key], limit=limit)
                return


def _tool_names(tools: Any) -> tuple[str, ...]:
    names: list[str] = []
    if not isinstance(tools, list):
        return ()
    for tool in tools:
        if not isinstance(tool, dict):
            continue
        name = tool.get("name")
        if not name and isinstance(tool.get("function"), dict):
            name = tool["function"].get("name")
        if not name and isinstance(tool.get("tool"), dict):
            name = tool["tool"].get("name")
        if isinstance(name, str) and name and name not in names:
            names.append(name[:200])
            if len(names) >= 50:
                break
    return tuple(names)


def _tool_count(tools: Any) -> int:
    return len(tools) if isinstance(tools, list) else 0


def _extract_anthropic(payload: dict[str, Any]) -> RequestMetadata:
    collector: list[str] = []
    state = {"total": 0, "kept": 0}
    system_chars = 0

    system = payload.get("system")
    if system is not None:
        before = state["total"]
        _collector_add_text(collector, state, system, limit=MAX_ROUTING_TEXT)
        system_chars = state["total"] - before

    messages = payload.get("messages")
    message_count = len(messages) if isinstance(messages, list) else 0
    if isinstance(messages, list):
        for message in messages:
            if isinstance(message, dict):
                _collector_add_text(collector, state, message.get("content"), limit=MAX_ROUTING_TEXT)

    tools = payload.get("tools")
    text = "".join(collector)
    return RequestMetadata(
        protocol=ANTHROPIC_MESSAGES,
        model=str(payload.get("model") or ""),
        stream=bool(payload.get("stream")),
        message_count=message_count,
        prompt_chars=state["total"],
        system_chars=system_chars,
        tool_count=_tool_count(tools),
        tool_names=_tool_names(tools),
        text=text,
        has_code="```" in text,
    )


def _extract_openai_responses(payload: dict[str, Any]) -> RequestMetadata:
    collector: list[str] = []
    state = {"total": 0, "kept": 0}
    system_chars = 0

    instructions = payload.get("instructions")
    if instructions is not None:
        before = state["total"]
        _collector_add_text(collector, state, instructions, limit=MAX_ROUTING_TEXT)
        system_chars = state["total"] - before

    message_count = 0
    input_value = payload.get("input")
    if isinstance(input_value, str):
        _collector_add_text(collector, state, input_value, limit=MAX_ROUTING_TEXT)
        message_count = 1
    elif isinstance(input_value, list):
        for item in input_value:
            if not isinstance(item, dict):
                _collector_add_text(collector, state, item, limit=MAX_ROUTING_TEXT)
                continue
            item_type = str(item.get("type") or "")
            if item_type in ("message", ""):
                message_count += 1
                _collector_add_text(collector, state, item.get("content"), limit=MAX_ROUTING_TEXT)
            elif item_type in ("function_call_output", "custom_tool_call_output"):
                _collector_add_text(collector, state, item.get("output"), limit=MAX_ROUTING_TEXT)
            elif item_type == "reasoning":
                _collector_add_text(collector, state, item.get("summary"), limit=MAX_ROUTING_TEXT)
                _collector_add_text(collector, state, item.get("content"), limit=MAX_ROUTING_TEXT)

    tools = payload.get("tools")
    text = "".join(collector)
    return RequestMetadata(
        protocol=OPENAI_RESPONSES,
        model=str(payload.get("model") or ""),
        stream=bool(payload.get("stream")),
        message_count=message_count,
        prompt_chars=state["total"],
        system_chars=system_chars,
        tool_count=_tool_count(tools),
        tool_names=_tool_names(tools),
        text=text,
        has_code="```" in text,
    )


def _extract_openai_chat(payload: dict[str, Any]) -> RequestMetadata:
    collector: list[str] = []
    state = {"total": 0, "kept": 0}

    messages = payload.get("messages")
    message_count = len(messages) if isinstance(messages, list) else 0
    if isinstance(messages, list):
        for message in messages:
            if isinstance(message, dict):
                _collector_add_text(collector, state, message.get("content"), limit=MAX_ROUTING_TEXT)

    tools = payload.get("tools")
    text = "".join(collector)
    return RequestMetadata(
        protocol=OPENAI_CHAT,
        model=str(payload.get("model") or ""),
        stream=bool(payload.get("stream")),
        message_count=message_count,
        prompt_chars=state["total"],
        system_chars=0,
        tool_count=_tool_count(tools),
        tool_names=_tool_names(tools),
        text=text,
        has_code="```" in text,
    )


def extract_request_metadata(protocol: str, payload: dict[str, Any]) -> RequestMetadata:
    if not isinstance(payload, dict):
        return RequestMetadata(protocol=protocol)
    if protocol == ANTHROPIC_MESSAGES:
        return _extract_anthropic(payload)
    if protocol == OPENAI_RESPONSES:
        return _extract_openai_responses(payload)
    if protocol == OPENAI_CHAT:
        return _extract_openai_chat(payload)
    return RequestMetadata(protocol=protocol)


def has_tool_result(protocol: str, payload: dict[str, Any]) -> bool:
    """Return True if this request already contains a tool result.

    Used by the mock gateway to avoid returning another tool call after the
    real agent has executed the first one.
    """

    if protocol == ANTHROPIC_MESSAGES:
        messages = payload.get("messages")
        if isinstance(messages, list):
            for message in messages:
                if not isinstance(message, dict):
                    continue
                content = message.get("content")
                if isinstance(content, list) and any(
                    isinstance(block, dict) and block.get("type") == "tool_result"
                    for block in content
                ):
                    return True
    elif protocol == OPENAI_CHAT:
        messages = payload.get("messages")
        if isinstance(messages, list):
            for message in messages:
                if isinstance(message, dict) and (
                    message.get("role") == "tool" or message.get("tool_call_id")
                ):
                    return True
    elif protocol == OPENAI_RESPONSES:
        items = payload.get("input")
        if isinstance(items, list):
            for item in items:
                if isinstance(item, dict) and item.get("type") in (
                    "function_call_output",
                    "custom_tool_call_output",
                ):
                    return True
    return False


def is_supported_host(host: str | None) -> bool:
    return normalize_host(host) in SUPPORTED_HOSTS


def to_log_dict(meta: RequestMetadata) -> dict[str, Any]:
    """Return only non-secret metadata suitable for JSONL logging."""
    return {
        "protocol": meta.protocol,
        "model": meta.model,
        "stream": meta.stream,
        "message_count": meta.message_count,
        "prompt_chars": meta.prompt_chars,
        "system_chars": meta.system_chars,
        "tool_count": meta.tool_count,
        "tool_names": list(meta.tool_names),
        "has_code": meta.has_code,
    }
