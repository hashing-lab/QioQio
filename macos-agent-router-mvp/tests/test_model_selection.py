import pytest

from router.model_selection import ModelSelectionStrategy


def strategy():
    return ModelSelectionStrategy(
        data={
            "default": {"provider": "mock", "model": "mock-fast"},
            "endpoints": {"openai-responses": {"model": "mock-strong"}},
            "applications": {"signing:com.example.agent": {"model": "mock-strong"}},
            "allowed_models": ["mock-fast", "mock-strong"],
        }
    )


def test_default_and_endpoint():
    s = strategy()
    assert s.choose(endpoint_id="unknown").model == "mock-fast"
    assert s.choose(endpoint_id="openai-responses").model == "mock-strong"


def test_application_and_manual_precedence():
    s = strategy()
    selection = s.choose(
        endpoint_id="openai-responses",
        application_key="signing:com.example.agent",
    )
    assert selection.model == "mock-strong"
    assert selection.source == "application"
    manual = s.choose(
        endpoint_id="openai-responses",
        application_key="signing:com.example.agent",
        manual={"model": "mock-fast"},
    )
    assert manual.model == "mock-fast"
    assert manual.source == "manual"


def test_session_stickiness():
    s = strategy()
    first = s.choose(endpoint_id="unknown", session_id="s1")
    assert first.source == "default"
    second = s.choose(endpoint_id="openai-responses", session_id="s1")
    assert second.source == "session"
    assert second.model == first.model


def test_invalid_model_rejected(tmp_path):
    s = ModelSelectionStrategy(path=tmp_path / "models.json")
    with pytest.raises(ValueError):
        s.write({"default": {"model": "gpt-5-real"}})
