"""Stage 4 task §E: TLS/CA boundary tripwires.

These are source-inspection tripwires, not behaviour tests: they pin the
invariant that no code path in the gateway/addon/orchestrator wiring may
disable upstream TLS certificate verification.  The actual behavioural proof
that the raw tunnel keeps certificate verification on is
``tests/test_frontend_proxy.py`` (self-signed origin must fail by default).

Installing/trusting CA material in the real system is forbidden in this
suite; only isolated confdir artifacts are ever referenced.
"""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

FORBIDDEN_MARKERS = (
    "ssl_insecure",
    "CERT_NONE",
    "check_hostname = False",
    "check_hostname=False",
    "verify=False",
    "set_ssl_insecure",
)


def source(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def test_addon_never_disables_upstream_verification():
    text = source("addons/llm_interceptor.py")
    for marker in FORBIDDEN_MARKERS:
        assert marker not in text, f"addon contains TLS-verification bypass marker: {marker}"


def test_gateway_upstream_probe_keeps_default_ssl_context():
    text = source("gateway/upstream.py")
    assert "ssl.create_default_context()" in text
    for marker in FORBIDDEN_MARKERS:
        assert marker not in text, f"gateway probe contains TLS-verification bypass marker: {marker}"


def test_orchestrator_does_not_pass_ssl_insecure_to_mitmdump():
    text = source("router/orchestrator.py")
    assert "--ssl-insecure" not in text
    assert "ssl_insecure" not in text


def test_frontend_tls_termination_untouched_by_gateway_routing():
    # The frontend relay path must not grow any certificate-handling logic of
    # its own: MITM TLS termination belongs to mitmproxy, raw tunnel bytes are
    # never inspected.
    text = source("router/frontend.py")
    for marker in FORBIDDEN_MARKERS:
        assert marker not in text, f"frontend contains TLS-verification bypass marker: {marker}"
