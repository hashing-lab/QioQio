from router.discovery import DiscoveryStore, application_id
from router.policy import AppIdentity, BypassPolicy


def identity(**kwargs):
    base = dict(
        name="Python Agent",
        executable="/opt/tools/agent.py",
        source="socket_attribution",
        confidence="best_effort",
        pid=1234,
    )
    base.update(kwargs)
    return AppIdentity(**base)


def test_discovery_dedupes_by_stable_identity(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    app = identity()
    store.observe(app, host="api.openai.com", policy="inherit")
    store.observe(app, host="api.anthropic.com", policy="inherit")
    records = store.list()
    assert len(records) == 1
    assert set(records[0]["endpoints"]) == {"api.openai.com", "api.anthropic.com"}
    assert records[0]["applicationId"] == application_id(app)


def test_launch_session_is_recorded(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    app = identity(launch_session_id="launch-1", source="console_launch", confidence="authoritative")
    store.observe(app, host="api.openai.com")
    record = store.list()[0]
    assert record["launchSessionId"] == "launch-1"
    assert record["source"] == "console_launch"
    assert record["confidence"] == "authoritative"


def test_policy_override_is_reflected(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    policy = BypassPolicy(data={}, overrides_path=tmp_path / "overrides.json")
    app = identity(signing_identifier="com.example.agent")
    store.observe(app, host="api.openai.com")
    app_id = application_id(app)
    policy.set_application_policy(app.stable_key, "bypass_llm")
    record = store.get(app_id, policy)
    assert record["policy"] == "bypass_llm"
