"""Deterministic, intentionally simple mock routing rules.

This is not a trained difficulty classifier.  It exists to demonstrate that a
captured request can be routed to a different model without changing the
agent's endpoint configuration.  Rules are stable so they are easy to test.
"""

from __future__ import annotations

from dataclasses import dataclass

from capture.llm import RequestMetadata

FAST_MODEL = "mock-fast"
STRONG_MODEL = "mock-strong"

COMPLEX_TERMS = (
    "prove",
    "derive",
    "debug",
    "analyze",
    "analyse",
    "architecture",
    "step by step",
    "reason",
    "algorithm",
    "refactor",
    "optimize",
    "design",
    "trade-off",
    "tradeoff",
    "root cause",
    "why does",
    "explain in depth",
    "plan",
)

STRONG_MODEL_HINTS = ("opus", "o3", "o4", "gpt-5", "-pro", "pro-")
FAST_MODEL_HINTS = ("haiku", "mini", "nano", "flash", "small")


@dataclass(frozen=True)
class RouteDecision:
    model: str
    score: float
    reason: str
    signals: tuple[str, ...] = ()

    @property
    def is_strong(self) -> bool:
        return self.model == STRONG_MODEL


def _clamp(value: float) -> float:
    return max(0.0, min(1.0, value))


def decide(meta: RequestMetadata, threshold: float = 0.5) -> RouteDecision:
    """Route short/simple prompts to mock-fast and complex ones to mock-strong."""

    score = 0.0
    signals: list[str] = []

    if meta.prompt_chars >= 1200:
        score += 0.45
        signals.append(f"long:{meta.prompt_chars}")
    elif meta.prompt_chars >= 500:
        score += 0.2
        signals.append(f"medium:{meta.prompt_chars}")

    text_lower = meta.text.lower()
    matched_terms = [term for term in COMPLEX_TERMS if term in text_lower]
    if matched_terms:
        term_score = min(0.6, 0.3 * len(matched_terms))
        score += term_score
        signals.append("complex:" + ",".join(matched_terms[:4]))

    if meta.tool_count:
        tool_score = 0.1 if meta.tool_count < 4 else 0.2
        score += tool_score
        signals.append(f"tools:{meta.tool_count}")

    if meta.has_code:
        score += 0.1
        signals.append("code")

    if meta.message_count >= 6:
        score += 0.1
        signals.append(f"multi_turn:{meta.message_count}")

    model_lower = meta.model.lower()
    if any(hint in model_lower for hint in STRONG_MODEL_HINTS):
        score += 0.15
        signals.append("model_hint:strong")
    if any(hint in model_lower for hint in FAST_MODEL_HINTS):
        score -= 0.2
        signals.append("model_hint:fast")

    score = _clamp(score)
    model = STRONG_MODEL if score >= threshold else FAST_MODEL
    reason = ",".join(signals) if signals else f"short:{meta.prompt_chars}"
    return RouteDecision(model=model, score=round(score, 3), reason=reason, signals=tuple(signals))
