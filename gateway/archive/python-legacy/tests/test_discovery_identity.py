"""Stage 6: process discovery, application identity and per-app policy.

Task book §A–§F: the four identity sources, stable-key priority (launch >
signing > bundle > exec, interpreter scripts carved out), the discovery
registry (unknown stays unknown, live running state, UI metadata), the
ingress-aware application bypass, and the endpoint-first guarantee that
identity failures never affect known-LLM-endpoint routing.
"""

from __future__ import annotations

import json
import os

import pytest

from router.discovery import DiscoveryStore, application_id, is_diagnostic_stable_key
from router.endpoints import DEFAULT_DATA, EndpointRegistry
from router.policy import (
    BYPASS_UNAVAILABLE_REASON,
    AppIdentity,
    BypassPolicy,
    OrderedRuleStore,
    PolicyEvaluator,
    RoutingRule,
    RuleAction,
    RuleMatch,
    application_bypass_available,
)
from router.process_info import (
    ProcessAttributor,
    ProcessInfo,
    pid_alive,
    process_start_time,
    script_from_command,
    verify_process,
)


def identity(**kwargs):
    base = dict(
        name="agent",
        executable="/opt/agent",
        source="socket_attribution",
        confidence="best_effort",
        pid=1234,
    )
    base.update(kwargs)
    return AppIdentity(**base)


def registry():
    return EndpointRegistry(data=DEFAULT_DATA)


def make_policy(tmp_path, policy_data=None, rules=None):
    return BypassPolicy(
        data=policy_data or {},
        overrides_path=tmp_path / "overrides.json",
        rules=OrderedRuleStore(path=tmp_path / "rules.json", data=rules),
    )


def evaluate_request(policy, reg, host="api.openai.com", path="/v1/responses", **kwargs):
    match = kwargs.pop("match", None) or reg.match(host, 443, "POST", path)
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=reg)
    return evaluator.evaluate(
        app=kwargs.pop("app", identity()),
        host=host,
        port=443,
        phase="request",
        match=match,
        method="POST",
        path=path,
        **kwargs,
    )


# ---------------------------------------------------------------------------
# §A identity sources: confidence honesty + no User-Agent inference
# ---------------------------------------------------------------------------


def test_console_launch_source_is_authoritative(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    store.observe(
        identity(source="console_launch", confidence="authoritative", launch_session_id="launch-1"),
        host="api.openai.com",
    )
    record = store.list()[0]
    assert record["source"] == "console_launch"
    assert record["confidence"] == "authoritative"
    assert record["ingressSources"] == ["console_launch"]


def test_network_extension_source_is_metadata_only(tmp_path):
    """The transparent-proxy path provides PID/path metadata only (ARCH §4).

    A network_extension identity claiming authoritative confidence is capped
    at best_effort at ingestion - it must never be recorded as authoritative.
    """
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    store.observe(
        identity(source="network_extension", confidence="authoritative", pid=777),
        host="api.anthropic.com",
    )
    record = store.list()[0]
    assert record["source"] == "network_extension"
    assert record["confidence"] == "best_effort"
    assert record["ingressSources"] == ["network_extension"]


def test_socket_attribution_maps_to_system_proxy_ingress(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    store.observe(identity(), host="api.openai.com")
    record = store.list()[0]
    assert record["source"] == "socket_attribution"
    assert record["ingressSources"] == ["system_proxy"]


def test_no_user_agent_identity_inference(tmp_path, monkeypatch):
    """Identity comes from socket metadata only; HTTP headers are never read.

    Even a User-Agent loudly claiming to be a specific agent must not change
    the attribution (task F).  ``app_identity`` takes no header input at all,
    and ``session_auth_status`` only consumes ``Proxy-Authorization``.
    """
    from tests.test_frontend_proxy import make_config

    from router.frontend import FrontendRuntime

    monkeypatch.setattr(
        "router.process_info.ProcessAttributor.by_local_port",
        lambda self, port: ProcessInfo(
            pid=4242,
            executable="/usr/bin/curl",
            name="curl",
            start_time=111.0,
        ),
    )
    runtime = FrontendRuntime(make_config(tmp_path))
    fake_ua = "Mozilla/5.0 FakeBrowser CodexCLI/9.9 claude-code/2.0"
    identity_from_socket = runtime.app_identity(50000)
    assert identity_from_socket.name == "curl"
    assert identity_from_socket.source == "socket_attribution"
    assert fake_ua not in json.dumps(identity_from_socket.to_dict())
    # Headers carrying the fake UA do not influence any auth/attribution state.
    assert runtime.session_auth_status([("User-Agent", fake_ua)]) == "unconfigured"
    assert runtime.session_auth_status([("User-Agent", fake_ua), ("X-Agent", fake_ua)]) == "unconfigured"


def test_socket_race_close_before_lookup_is_unknown(tmp_path, monkeypatch):
    """A connection that closes before ``lsof`` runs attributes to unknown."""
    from tests.test_frontend_proxy import make_config

    from router.frontend import FrontendRuntime

    monkeypatch.setattr(
        "router.process_info.ProcessAttributor.by_local_port", lambda self, port: None
    )
    runtime = FrontendRuntime(make_config(tmp_path))
    app = runtime.app_identity(51000)
    assert app.source == "unknown"
    assert app.confidence == "unknown"
    assert app.stable_key == "unknown"


# ---------------------------------------------------------------------------
# §B stable identity: priority + interpreter carve-out + diagnostic fallback
# ---------------------------------------------------------------------------


def test_stable_key_priority_launch_then_signing_then_bundle_then_exec():
    full = identity(
        source="console_launch",
        confidence="authoritative",
        launch_session_id="launch-9",
        signing_identifier="com.example.agent",
        bundle_id="com.example.bundle",
    )
    assert full.stable_key.startswith("launch:")
    no_launch = identity(signing_identifier="com.example.agent", bundle_id="com.example.bundle")
    assert no_launch.stable_key == "signing:com.example.agent"
    only_bundle = identity(signing_identifier="", bundle_id="com.example.bundle")
    assert only_bundle.stable_key == "bundle:com.example.bundle"
    plain = identity(signing_identifier="", bundle_id="")
    assert plain.stable_key == "exec:/opt/agent"


def test_interpreter_scripts_do_not_merge_by_interpreter_path():
    """python3 a.py and python3 b.py are different agents (task B)."""
    interpreter = "/opt/homebrew/bin/python3.13"
    script_a = identity(executable=interpreter, script_path="/opt/tools/a.py", pid=100)
    script_b = identity(executable=interpreter, script_path="/opt/tools/b.py", pid=101)
    assert script_a.stable_key == "exec:/opt/tools/a.py"
    assert script_b.stable_key == "exec:/opt/tools/b.py"
    assert script_a.stable_key != script_b.stable_key
    # The interpreter's signing/bundle identity must not swallow the scripts.
    signed_interpreter = identity(
        executable=interpreter,
        signing_identifier="com.apple.python",
        script_path="/opt/tools/a.py",
    )
    assert signed_interpreter.stable_key == "exec:/opt/tools/a.py"
    # The same script through a different interpreter is the same agent.
    other_interpreter = identity(
        executable="/usr/bin/python3", script_path="/opt/tools/a.py", pid=102
    )
    assert other_interpreter.stable_key == script_a.stable_key


def test_launch_sessions_distinguish_interpreter_agents():
    """Console launch keeps declaring name/executable per session (task B)."""
    interpreter = "/usr/bin/python3"
    first = identity(
        executable=interpreter,
        name="writer-agent",
        source="console_launch",
        confidence="authoritative",
        launch_session_id="launch-a",
    )
    second = identity(
        executable=interpreter,
        name="coder-agent",
        source="console_launch",
        confidence="authoritative",
        launch_session_id="launch-b",
    )
    assert first.stable_key == "launch:/usr/bin/python3:writer-agent"
    assert second.stable_key == "launch:/usr/bin/python3:coder-agent"
    assert first.stable_key != second.stable_key


def test_pid_fallback_is_diagnostic_and_not_a_rule_key(tmp_path):
    """pid:<pid>:<start> stays diagnostic; policy writes on it are refused."""
    diag = identity(executable="", signing_identifier="", bundle_id="", pid=4321, process_start_time=99.0)
    assert diag.stable_key == "pid:4321:99.0"
    assert is_diagnostic_stable_key(diag.stable_key)
    policy = make_policy(tmp_path)
    with pytest.raises(ValueError):
        policy.set_application_policy(diag.stable_key, "bypass_llm")
    with pytest.raises(ValueError):
        policy.set_application_strategy("unknown", {"kind": "keep"})
    # Nothing was written.
    assert policy.application_policy(diag) == "inherit"


def test_claude_wrapper_sessions_get_launch_keys():
    """CLI-wrapper sessions share the launch-stable-key priority (contract §1.4)."""
    shimmed = identity(
        source="cli_wrapper",
        confidence="authoritative",
        launch_session_id="launch-cli-1",
        executable="/opt/homebrew/bin/codex",
    )
    assert shimmed.stable_key == "launch:/opt/homebrew/bin/codex:agent"


# ---------------------------------------------------------------------------
# §C discovery registry: unknown preserved, live running state, metadata
# ---------------------------------------------------------------------------


def test_unknown_sources_stay_unknown_and_separate(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    store.observe(identity(executable="", signing_identifier="", bundle_id="", pid=4321, process_start_time=10.0), host="api.openai.com")
    store.observe(identity(executable="", signing_identifier="", bundle_id="", pid=4322, process_start_time=20.0), host="api.anthropic.com")
    # A fully blind observation (no pid at all) lands in the shared unknown bucket.
    store.observe(AppIdentity(), host="example.com")
    apps = store.list()
    assert len(apps) == 3
    keys = {item["stableKey"] for item in apps}
    assert keys == {"pid:4321:10.0", "pid:4322:20.0", "unknown"}
    assert all(item["kind"] == "unknown" for item in apps)
    unknown = store.unknown_processes()
    assert len(unknown) == 3
    by_id = {item["pid"]: item for item in unknown}
    assert by_id[4321]["hosts"] == ["api.openai.com"]
    assert by_id[4321]["requests"] == 1
    assert by_id[4321]["ignored"] is False


def test_registry_running_requires_live_pid_and_flags_pid_reuse(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    live_pid = os.getpid()
    live_start = process_start_time(live_pid)
    key_identity = identity(executable="/opt/agent")
    store.observe(
        identity(executable="/opt/agent", pid=live_pid, process_start_time=live_start),
        host="api.openai.com",
    )
    record = store.get(application_id(key_identity))
    assert record["runtimeState"] == "match"
    assert record["running"] is True

    # Same stable application, but the recorded start time no longer matches:
    # the PID was reused by another process and must not report as running.
    store.observe(
        identity(executable="/opt/agent", pid=live_pid, process_start_time=(live_start or 0) - 100000.0),
        host="api.openai.com",
    )
    record = store.get(application_id(key_identity))
    assert record["runtimeState"] == "reused"
    assert record["running"] is False
    assert "pid_reused" in (record.get("runtimeNote") or "")

    # A dead PID (this test child would have exited) reports exited, not running.
    store.observe(identity(executable="/opt/agent", pid=999999999, process_start_time=1.0))
    store.observe(identity(executable="/opt/agent2", pid=999999999, process_start_time=1.0))
    dead = store.get(application_id(identity(executable="/opt/agent2")))
    assert dead["runtimeState"] == "exited"
    assert dead["running"] is False


def test_registry_metadata_pin_hide_and_ignore(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    app = identity(signing_identifier="com.example.agent")
    store.observe(app, host="api.openai.com")
    app_id = application_id(app)
    store.set_metadata(app_id, {"pinned": True, "hiddenFromDock": True})
    record = store.get(app_id)
    assert record["pinned"] is True
    assert record["hiddenFromDock"] is True
    # ignored unknown processes are flagged, never silently deleted
    unknown = identity(executable="", pid=5000, process_start_time=5.0)
    store.observe(unknown, host="api.openai.com")
    store.ignore(application_id(unknown))
    flagged = [item for item in store.unknown_processes() if item["pid"] == 5000]
    assert flagged[0]["ignored"] is True


def test_convert_unknown_promotes_display_only(tmp_path):
    """Conversion names the agent without rewriting honest attribution."""
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    unknown = identity(executable="", signing_identifier="", bundle_id="", pid=6000, process_start_time=7.0)
    store.observe(unknown, host="api.openai.com")
    app_id = application_id(unknown)
    converted = store.convert(app_id, name="My Unknown Agent", kind="custom")
    assert converted is not None
    assert converted["name"] == "My Unknown Agent"
    assert converted["kind"] == "custom"
    assert is_diagnostic_stable_key(converted["stableKey"])  # evidence unchanged
    with pytest.raises(ValueError):
        store.convert(app_id, kind="not-a-kind")


def test_descendants_and_request_aggregation(tmp_path):
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    app = identity(signing_identifier="com.example.agent", pid=311)
    store.observe(app, host="api.openai.com", descendants=[312, 313])
    store.observe(app, host="api.openai.com")
    store.observe(app, host="api.anthropic.com")
    record = store.get(application_id(app))
    assert record["descendants"] == [312, 313]
    assert record["requestCount"] == 3
    assert record["lastRequestAt"] == record["lastSeenAt"]
    assert set(record["endpoints"]) == {"api.openai.com", "api.anthropic.com"}
    assert record["pids"] == [311]
    assert record["lastUsedAt"] == record["lastRequestAt"]


def test_registry_canonical_shape_matches_contract(tmp_path):
    """The aggregated record carries the canonical Agent fields additively."""
    store = DiscoveryStore(tmp_path / "discovery.jsonl")
    store.observe(identity(signing_identifier="com.example.agent", pid=1234), host="api.openai.com")
    record = store.list()[0]
    for key in (
        "id",
        "stableKey",
        "name",
        "kind",
        "path",
        "bundleId",
        "signingIdentifier",
        "running",
        "pids",
        "ingressSources",
        "attribution",
        "pinned",
        "hiddenFromDock",
        "lastSeenAt",
        "strategyOverride",
    ):
        assert key in record, key
    assert record["id"] == record["applicationId"]
    assert record["path"] == record["executablePath"]
    assert record["attribution"] == {"source": "socket_attribution", "confidence": "best_effort"}
    assert record["strategyOverride"] == "inherit"


# ---------------------------------------------------------------------------
# §D application policy per ingress capability
# ---------------------------------------------------------------------------


def test_bypass_capability_follows_launch_provenance():
    assert application_bypass_available(
        identity(source="console_launch", confidence="authoritative", launch_session_id="launch-1")
    )
    assert application_bypass_available(
        identity(source="cli_wrapper", launch_session_id="launch-cli-1")
    )
    assert not application_bypass_available(identity())  # socket attribution
    assert not application_bypass_available(AppIdentity())  # unknown
    assert not application_bypass_available(None)


def test_app_bypass_all_effective_for_console_launch(tmp_path):
    policy = make_policy(tmp_path)
    app = identity(source="console_launch", confidence="authoritative", launch_session_id="launch-1")
    policy.set_application_policy(app.stable_key, "bypass_all")
    decision = evaluate_request(policy, registry(), app=app)
    assert decision.decision == "bypass"
    assert decision.reason == "application_bypass_all"
    assert decision.legacy_view().action == "passthrough"


def test_app_bypass_all_disabled_on_system_proxy(tmp_path):
    """System proxy cannot exempt a process: bypass degrades to passthrough."""
    policy = make_policy(tmp_path)
    app = identity(signing_identifier="com.example.private")
    policy.set_application_policy(app.stable_key, "bypass_all")
    decision = evaluate_request(policy, registry(), app=app, ingress_mode="system_proxy")
    assert decision.decision == "passthrough"
    assert decision.strategy == "bypass"  # what the user asked for
    assert decision.reason == BYPASS_UNAVAILABLE_REASON
    assert any("not realizable" in entry.note for entry in decision.trace)
    assert "passthrough" in decision.detail or "endpoint/host bypass" in decision.detail
    # The wire behavior is identical (raw tunnel); the bookkeeping is honest.
    assert decision.legacy_view().action == "passthrough"


def test_app_bypass_llm_degrades_on_system_proxy(tmp_path):
    policy = make_policy(tmp_path)
    app = identity(signing_identifier="com.example.private")
    policy.set_application_policy(app.stable_key, "bypass_llm")
    decision = evaluate_request(policy, registry(), app=app, ingress_mode="system_proxy")
    assert decision.decision == "passthrough"
    assert decision.reason == "application_bypass_llm_unavailable_on_ingress"


def test_app_bypass_rule_degrades_on_non_launch_ingress(tmp_path):
    """A bypass rule aimed at an app follows the same ingress capability."""
    reg = registry()
    socket_app = identity(executable="/opt/private-agent")
    launch_app = identity(
        executable="/opt/private-agent",
        source="console_launch",
        launch_session_id="launch-2",
    )
    rules = {
        "rules": [
            RoutingRule(
                id="app-bypass",
                name="app bypass",
                origin="custom",
                match=RuleMatch(app="*private-agent*"),
                action=RuleAction(kind="bypass"),
                order=10,
            ).to_dict()
        ]
    }
    policy = make_policy(tmp_path, rules=rules)
    degraded = evaluate_request(policy, reg, app=socket_app)
    assert degraded.decision == "passthrough"
    assert degraded.selected_rule_id == "app-bypass"
    effective = evaluate_request(policy, reg, app=launch_app)
    assert effective.decision == "bypass"


def test_unknown_application_known_endpoint_still_enters_gateway(tmp_path):
    """Endpoint-first: identity failure never blocks a known LLM endpoint."""
    policy = make_policy(tmp_path)
    mystery = identity(executable="", signing_identifier="", bundle_id="", pid=8888, process_start_time=3.0)
    assert is_diagnostic_stable_key(mystery.stable_key)
    decision = evaluate_request(policy, registry(), app=mystery)
    assert decision.to_gateway
    assert decision.decision == "keep"
    # And an endpoint bypass (host scope) still works for that same app:
    bypass_policy = make_policy(tmp_path, policy_data={"bypass_endpoints": [{"host": "api.openai.com", "paths": ["/v1/models"]}]})
    reg = registry()
    match = reg.match("api.openai.com", 443, "POST", "/v1/models")
    assert bypass_policy.request(mystery, match, "api.openai.com", "/v1/models", "GET").action == "passthrough"


# ---------------------------------------------------------------------------
# process_info primitives: script detection, reuse guard, shared connections
# ---------------------------------------------------------------------------


def test_script_from_command_detection(tmp_path, monkeypatch):
    assert script_from_command("python3 -u /opt/agent.py --serve") == "/opt/agent.py"
    assert script_from_command("/usr/bin/python3 /opt/tools/b.py") == "/opt/tools/b.py"
    monkeypatch.chdir(tmp_path)
    (tmp_path / "server.js").write_text("console.log(1)\n", encoding="utf-8")
    assert script_from_command("node server.js --port 9") == "server.js"
    assert script_from_command("python3 -c 'print(1)'") == ""
    assert script_from_command("python3 -m http.server") == ""
    assert script_from_command("/usr/bin/curl https://example.com") == ""
    assert script_from_command("bash -lc 'curl example'") == ""
    assert script_from_command("") == ""


def test_verify_process_pid_reuse_guard():
    live = os.getpid()
    real_start = process_start_time(live)
    assert verify_process(live, real_start) == "match"
    assert verify_process(live, (real_start or 0) - 100000.0) == "reused"
    assert verify_process(live, None) == "unverified"
    assert verify_process(999999999, 1.0) == "exited"
    assert verify_process(None, 1.0) == "unverified"
    assert pid_alive(live) is True
    assert pid_alive(999999999) is False
    assert pid_alive(0) is False


def test_shared_connection_downgrades_confidence(monkeypatch):
    """Two processes on one local port -> attribution is not unique (task F)."""
    monkeypatch.setattr(
        "router.process_info.pids_for_local_port", lambda port, timeout=3.0: [31337, 31338]
    )

    def fake_describe(pid, source="socket_attribution"):
        return ProcessInfo(pid=pid, executable="/usr/bin/helper", name="helper", start_time=1.0)

    monkeypatch.setattr("router.process_info.describe_pid", fake_describe)
    attributor = ProcessAttributor(cache_ttl=0)
    info = attributor.by_local_port(60001)
    assert info is not None
    assert info.confidence == "unknown"
    assert info.note.startswith("shared_connection:")
    assert "2" in info.note


def test_attributor_drops_cache_for_dead_process(monkeypatch):
    """A cached attribution whose process exited must not survive the TTL."""
    calls: list[int] = []

    def fake_pids(port, timeout=3.0):
        calls.append(port)
        return [999999001] if len(calls) == 1 else [999999002]

    monkeypatch.setattr("router.process_info.pids_for_local_port", fake_pids)
    monkeypatch.setattr(
        "router.process_info.describe_pid",
        lambda pid, source="socket_attribution": ProcessInfo(pid=pid, executable="/usr/bin/x", name="x", start_time=1.0),
    )
    attributor = ProcessAttributor(cache_ttl=60)
    first = attributor.by_local_port(60002)
    assert first is not None and first.pid == 999999001
    # Within the TTL the cached PID is dead (unallocated) -> re-resolve.
    second = attributor.by_local_port(60002)
    assert second is not None and second.pid == 999999002


# ---------------------------------------------------------------------------
# Control API surface (contract §3.3)
# ---------------------------------------------------------------------------


class StubSupervisor:
    def __init__(self, discovery, registry, policy):
        self.discovery = discovery
        self.registry = registry
        self.policy = policy

    def status(self):
        return {"health": {"frontend": True}}


@pytest.fixture()
def api(tmp_path, monkeypatch):
    import socket as _socket
    import threading
    from http.server import ThreadingHTTPServer

    from router.control import ApiState, make_handler

    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    monkeypatch.setattr(
        "router.config.qioqio_config_file", lambda: tmp_path / "appsupport" / "config.json"
    )
    monkeypatch.setenv("AGENT_ROUTER_PROVIDERS", str(tmp_path / "providers.json"))
    discovery = DiscoveryStore(tmp_path / "discovery.jsonl")
    registry_obj = EndpointRegistry(data=DEFAULT_DATA)
    policy = BypassPolicy(
        data={},
        overrides_path=tmp_path / "overrides.json",
        rules=OrderedRuleStore(path=tmp_path / "rules.json", data={"rules": []}),
    )
    state = ApiState(
        StubSupervisor(discovery, registry_obj, policy),
        token="test-capability-token",
        rate_limit_per_minute=10000,
    )
    sock = _socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    server = ThreadingHTTPServer(("127.0.0.1", port), make_handler(state))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield port, discovery, policy
    server.shutdown()
    thread.join(timeout=3)
    server.server_close()


def api_request(port, path, method="GET", payload=None):
    import urllib.error
    import urllib.request

    data = json.dumps(payload).encode() if payload is not None else None
    headers = {"Authorization": "Bearer test-capability-token"}
    if data:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}", data=data, method=method, headers=headers
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            return response.status, json.loads(response.read() or b"null")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"{}")


def test_unknown_agents_endpoint_shape(api):
    port, discovery, _ = api
    unknown = identity(executable="", signing_identifier="", bundle_id="", pid=4321, process_start_time=10.0)
    discovery.observe(unknown, host="api.openai.com")
    status, body = api_request(port, "/api/agents/unknown")
    assert status == 200
    assert isinstance(body, list)
    assert body[0]["pid"] == 4321
    assert body[0]["process"] == "agent"
    assert body[0]["requests"] == 1
    assert body[0]["hosts"] == ["api.openai.com"]
    assert body[0]["ignored"] is False


def test_unknown_ignore_and_convert_endpoints(api):
    port, discovery, _ = api
    unknown = identity(executable="", signing_identifier="", bundle_id="", pid=4322, process_start_time=11.0)
    discovery.observe(unknown, host="api.anthropic.com")
    unknown_id = application_id(unknown)
    status, body = api_request(port, f"/api/agents/unknown/{unknown_id}/ignore", "POST")
    assert status == 200 and body["ok"] is True
    status, body = api_request(port, f"/api/agents/unknown/{unknown_id}/convert", "POST", {"name": "Named Agent", "kind": "custom"})
    assert status == 200
    assert body["application"]["name"] == "Named Agent"
    assert body["application"]["kind"] == "custom"
    status, _ = api_request(port, f"/api/agents/unknown/{unknown_id}/bogus", "POST")
    assert status == 404
    status, _ = api_request(port, "/api/agents/unknown/app-does-not-exist/ignore", "POST")
    assert status == 404
    # A stably identified agent is not an unknown process: 404, not convertible.
    agent = identity(signing_identifier="com.example.agent")
    discovery.observe(agent, host="api.openai.com")
    status, _ = api_request(port, f"/api/agents/unknown/{application_id(agent)}/convert", "POST", {"name": "x"})
    assert status == 404


def test_unknown_ignore_endpoint_can_unignore(api):
    """UI-API-3: the「取消忽略」action must actually clear the flag.

    POST .../ignore with {"ignored": false} flips the metadata back; without
    a body the endpoint keeps its backward-compatible ignore=True default.
    """
    port, discovery, _ = api
    unknown = identity(executable="", signing_identifier="", bundle_id="", pid=4323, process_start_time=12.0)
    discovery.observe(unknown, host="api.openai.com")
    unknown_id = application_id(unknown)
    status, _ = api_request(port, f"/api/agents/unknown/{unknown_id}/ignore", "POST", {})
    assert status == 200
    status, body = api_request(port, "/api/agents/unknown")
    flagged = {row["id"]: row for row in body}
    assert flagged[unknown_id]["ignored"] is True
    status, _ = api_request(port, f"/api/agents/unknown/{unknown_id}/ignore", "POST", {"ignored": False})
    assert status == 200
    status, body = api_request(port, "/api/agents/unknown")
    flagged = {row["id"]: row for row in body}
    assert flagged[unknown_id]["ignored"] is False


def test_application_patch_ui_metadata(api):
    port, discovery, _ = api
    agent = identity(signing_identifier="com.example.agent")
    discovery.observe(agent, host="api.openai.com")
    app_id = application_id(agent)
    status, body = api_request(port, f"/api/applications/{app_id}", "PATCH", {"pinned": True, "hiddenFromDock": True, "name": "Pinned Agent"})
    assert status == 200
    application = body["application"]
    assert application["pinned"] is True
    assert application["hiddenFromDock"] is True
    assert application["name"] == "Pinned Agent"
    status, _ = api_request(port, f"/api/applications/{app_id}", "PATCH", {"kind": "bogus"})
    assert status == 400


def test_application_patch_bypass_gate_follows_ingress(api):
    port, discovery, policy = api
    # System-proxy-only app: canonical bypass write is refused with the reason.
    socket_app = identity(signing_identifier="com.example.private")
    discovery.observe(socket_app, host="api.openai.com")
    socket_id = application_id(socket_app)
    status, body = api_request(port, f"/api/applications/{socket_id}", "PATCH", {"strategy": {"kind": "bypass"}})
    assert status == 409
    assert body["error"] == "bypass_unavailable_for_ingress"
    assert policy.application_strategy(socket_app) == "inherit"
    # Legacy vocabulary stays writable during migration (evaluator degrades).
    status, body = api_request(port, f"/api/applications/{socket_id}", "PATCH", {"policy": "bypass_llm"})
    assert status == 200
    assert body["application"]["policy"] == "bypass_llm"
    # pid-keyed diagnostic records cannot receive policy writes at all.
    diag = identity(executable="", pid=7000, process_start_time=2.0)
    discovery.observe(diag, host="api.openai.com")
    status, body = api_request(port, f"/api/applications/{application_id(diag)}", "PATCH", {"policy": "bypass_llm"})
    assert status == 400

    # Console-launched app: bypass write is accepted and effective.
    launch_app = identity(source="console_launch", confidence="authoritative", launch_session_id="launch-77", signing_identifier="com.example.launch")
    discovery.observe(launch_app, host="api.openai.com")
    status, body = api_request(port, f"/api/applications/{application_id(launch_app)}", "PATCH", {"strategy": {"kind": "bypass"}})
    assert status == 200
    assert policy.application_strategy(launch_app) == "bypass"


def test_discovery_endpoint_payload_is_canonical_superset(api):
    port, discovery, _ = api
    agent = identity(signing_identifier="com.example.agent", pid=1234)
    discovery.observe(agent, host="api.openai.com")
    status, body = api_request(port, "/api/discovery")
    assert status == 200
    record = body["applications"][0]
    # legacy keys intact (additive-only contract)
    for key in ("applicationId", "stableKey", "executablePath", "pid", "endpoints", "policy", "firstSeenAt", "lastSeenAt", "source", "confidence"):
        assert key in record, key
    # canonical keys present (UI agentFromCanonical depends on them)
    for key in ("id", "kind", "path", "running", "pids", "ingressSources", "attribution", "pinned", "hiddenFromDock", "strategyOverride"):
        assert key in record, key
