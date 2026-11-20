# Evidence index

All evidence was produced on the machine documented in
`01-environment-and-extension.txt` on 2026-11-20 (Asia/Shanghai local time;
UTC timestamps appear in JSONL logs).

| File | What it proves |
|---|---|
| `01-environment-and-extension.txt` | macOS/Xcode/mitmproxy/agent versions; system extension approval state; Redirector signature, notarization, `LSUIElement`, entitlements; Clash system proxy/TUN state; project CA |
| `02-curl-local-acceptance.txt` | 19/19 automated checks: transparent curl HTTPS, JSON, SSE, PID scoping, non-target control, idempotent start, restart restore, DNS/non-LLM passthrough |
| `03-claude-code-agent.txt` | Claude Code 2.1.311 under transparent local capture: text/SSE plus Bash tool call and second multi-turn request |
| `04-codex-agent.txt` | Codex 0.171.0 via explicit proxy: WebSocket -> 426 -> HTTP SSE; text plus `exec_command` tool call and second turn |
| `05-clash-matrix.txt` | Clash/FlClash matrix: TUN direct capture PASS; system-proxy loopback transparent capture BLOCKED; explicit proxy chain PASS; gateway egress PASS; no-Clash NOT TESTED |
| `06-pytest.txt` | 23 unit/gateway tests pass |
| `07-cancellation.txt` | Client disconnect during SSE: gateway `client_disconnected=true`, addon `Client disconnected.`, stats `client_disconnects=1` |
| `08-codex-local-capture-blocked.txt` | Codex WebSocket upgrade captured/refused, but HTTPS POST did not create a new flow and was not captured; transparent POST claim withheld |
| `09-loopback-not-delivered.txt` | A target PID connecting to a local HTTP server is not delivered to NETransparentProxyProvider; explains the Clash system-proxy limitation |
| `10-abnormal-exit.txt` | SIGKILL of mitmdump: same target PID later makes a new connection and is not intercepted; gateway has no request |
| `11-codex-ws-protocol.txt` | Codex 0.171.0 source-level WebSocket URL, handshake, client/server JSON, tool and interrupt protocol; observed warmup/turn shapes; unsupported events |
| `12-codex-ws-explicit-proxy.txt` | Codex native WebSocket through the explicit proxy: 11/11 PASS, addon/gateway metadata logs, no HTTP POST |
| `13-codex-ws-transparent.txt` | Codex native WebSocket through macOS Local Capture with no `HTTPS_PROXY`: 9/9 PASS, PID-scoped capture, warmup→tool→final id chain |
| `14-ws-pytest.txt` | 35 pytest tests pass, including 12 WebSocket tests (handshake, warmup, tool, interrupt, close, SIGTERM, oversized, WS→SSE, upstream failure) |
| `15-ws-upstream-interrupt.txt` | WebSocket→HTTP SSE conversion event traces and `response.interrupt` → `response.incomplete` → socket reuse |
| `16-regression-claude-curl.txt` | After the WS changes: curl 19/19 and Claude Code 3/3 still PASS |
| `17-system-proxy-snapshot.txt` | Complete read-only SystemConfiguration snapshot: SCDynamicStore active + SCPreferences per-service + networksetup/scutil |
| `18-system-proxy-takeover-restore.txt` | Real takeover/restore: `6/6 PASS`, original snapshot verified |
| `19-endpoint-bypass-matrix.txt` | Endpoint-first matrix `8/8 PASS`: unknown app, unsupported path/body, app/endpoint bypass, custom endpoint |
| `20-process-discovery-launch.txt` | Socket attribution + console launch session: dedicated proxy port, root PID, authoritative association |
| `21-watchdog-recovery.txt` | Watchdog crash restore, stale-journal recovery, external change protection, upstream failure rollback |
| `22-model-selection-agent-regression.txt` | Manual/endpoint/session model selection; Codex WS and Claude SSE/tool regression |
| `23-system-proxy-agent-behavior.txt` | What System Proxy alone captures: Python/CFNetwork works; Codex WS and Claude CLI need env/extension |
| `24-launch-child-tree.txt` | Console launch root PID + child PID descendants; child traffic associated to the launch session |

Privacy:

* Logs are metadata-only. Prompts, request bodies, cookies, OAuth tokens and
  API keys are not written by the addon or gateway.
* WebSocket logs contain event types, model names, tool names, character
  counts and response ids only; `response.create` input and tool output text
  are not logged.
* Launch-session logs contain executable paths, PIDs, launch ids and redacted
  argument lists; environment values are never written.
* The agent tests use isolated `HOME`/`CLAUDE_CONFIG_DIR`/`CODEX_HOME` and
  test-only dummy keys. They do not read the user's real agent credentials.
* The `x-api-key: dummy` header in an early smoke-test transcript is a literal
  dummy value used only for the test.
* Test-only dummy keys may appear in captured agent stderr (masked by the
  agent); they are not real credentials.
