# macOS LLM Router MVP

Endpoint-first local LLM routing for macOS, with two working ingress paths:

1. **System Proxy mode (new)** — own the macOS HTTP/HTTPS system proxy, route
   known LLM Endpoints to a local gateway, raw-tunnel everything else to
   Clash/direct. No preset agent allowlist is required.
2. **Network Extension Local Capture (retained)** — process-scoped transparent
   capture through the official mitmproxy Redirector, including Codex native
   Responses WebSocket.

```text
System Proxy mode
  App -> macOS System Proxy (127.0.0.1:18080)
         |
         +-- Bypass / unknown endpoint -> raw CONNECT tunnel -> Clash/direct
         |
         +-- known LLM endpoint -> internal mitmproxy (18081)
                                      |
                                      +-- supported route -> Gateway (8787)
                                      +-- unsupported    -> original forwarding
                                      |
                                      +-- CodexWS / Anthropic / Chat mock

Network Extension mode
  App -> macOS NETransparentProxyProvider -> mitmdump -> Gateway
```

This is an MVP for feasibility, not a product: no desktop UI, no auto
task-difficulty classifier, no auto model selection, no OTA updates.

---

## Results at a glance

| Area | Result |
|---|---|
| Take over macOS System Proxy | **PASS** — automated 6/6 |
| Clash as explicit upstream | **PASS** — system proxy on/off, direct mode |
| Unknown app -> known LLM Endpoint | **PASS** — curl/Python -> Gateway |
| Known endpoint, unsupported path/method/body | **PASS** — original passthrough |
| Application / Endpoint Bypass | **PASS** — real 401 instead of mock |
| Custom OpenAI-compatible Endpoint | **PASS** — hot-reloaded |
| Process discovery from socket | **PASS, best_effort** |
| Console Launch Session | **PASS, authoritative** |
| Child process association | **PASS** when env is inherited |
| Gateway crash, ordinary traffic | **PASS** — GitHub/npm still work |
| Watchdog after main process crash | **PASS** — restores proxy in ~3s |
| Stale journal / simulated reboot | **PASS** — `router recover` |
| User changes proxy while active | **PASS** — detected, not overwritten |
| Codex native WebSocket regression | **PASS** through Frontend + `HTTPS_PROXY` |
| Claude Code HTTP/SSE regression | **PASS** through Frontend + `HTTPS_PROXY` |
| Codex/Claude with System Proxy only | **BLOCKED** — clients ignore macOS system proxy |
| Real no-Clash / TUN / reboot / FlClash crash | **NOT TESTED** |

Details:

- [SYSTEM-PROXY-VALIDATION-REPORT.md](SYSTEM-PROXY-VALIDATION-REPORT.md)
- [PROCESS-DISCOVERY-REPORT.md](PROCESS-DISCOVERY-REPORT.md)
- [BYPASS-COMPATIBILITY-REPORT.md](BYPASS-COMPATIBILITY-REPORT.md)
- [CODEX-WS-TEST-REPORT.md](CODEX-WS-TEST-REPORT.md)
- [FEASIBILITY-REPORT.md](FEASIBILITY-REPORT.md)

---

## Requirements

- macOS 13+ (tested on macOS 15.6, arm64; SIP enabled).
- Python 3.10+ (tested 3.15 / 3.13 test venv).
- `mitmdump` 12.3.1 (Homebrew cask) for the internal MITM proxy.
- `swiftc` (Xcode Command Line Tools) to build the read-only
  SystemConfiguration snapshot helper.
- `networksetup`, `scutil`, `lsof`, `ps`, `codesign`.
- Optional: Clash/Mihomo HTTP proxy (default `127.0.0.1:7890`).
- Optional: Claude Code / Codex for real-agent tests.

No root, no SIP disable, no private API, no DYLD injection.

---

## System Proxy quick start

```bash
cd macos-agent-router-mvp

# 1. Read-only snapshot of active + per-service proxy configuration
./scripts/routerctl.sh snapshot

# 2. Take over (HTTP/HTTPS -> 127.0.0.1:18080; upstream auto-detected)
./scripts/routerctl.sh takeover --upstream auto

# 3. Inspect
./scripts/routerctl.sh status
./scripts/routerctl.sh discovery
./scripts/routerctl.sh endpoints

# 4. Launch an agent from the console with a dedicated proxy port
./scripts/routerctl.sh launch --name my-agent --cwd "$PWD" -- \
  python3 tests/fixtures/unknown_agent.py
./scripts/routerctl.sh sessions

# 5. Restore the original System Proxy
./scripts/routerctl.sh restore
```

**Warning:** `takeover` changes the macOS System Proxy. A Recovery Journal is
written before the change; `restore` verifies the original snapshot. If you
prefer an automated live test with cleanup:

```bash
./scripts/test_router_system_proxy.sh --yes
```

The test refuses to run without `--yes`.

### Ports

| Port | Component |
|---|---|
| `127.0.0.1:18080` | System Proxy Frontend (HTTP proxy + CONNECT) |
| `127.0.0.1:18081` | Internal mitmproxy (Frontend-only, token-protected) |
| `127.0.0.1:8787` | Local mock Gateway |
| `127.0.0.1:18082` | Control API / supervisor |

### Recovery

```bash
./scripts/routerctl.sh recover --force   # stale journal after crash/reboot
./scripts/routerctl.sh doctor            # control/frontend/gateway/network
```

- Watchdog restores the snapshot if the control process dies.
- If the user or Clash changes the proxy, Router marks `external_change` and
  **does not overwrite** the new configuration.
- If restore fails and the proxy still points at Frontend, Frontend is kept
  alive so the network is not cut.

---

## Endpoint-first routing

`config/endpoints.json` is the primary routing input:

```json
{
  "id": "openai-responses",
  "provider": "openai",
  "hosts": ["api.openai.com"],
  "ports": [443],
  "protocols": ["https", "websocket"],
  "adapter": "openai_responses",
  "routes": [
    {"path": "/v1/responses", "methods": ["POST"], "protocols": ["https"]},
    {"path": "/v1/responses", "methods": ["GET"], "protocols": ["websocket"]}
  ]
}
```

Matching is Host + Port + Method + Path (+ WebSocket upgrade). TLS SNI is
carried by the CONNECT authority. Unknown apps are welcome: an unknown process
that hits a known route goes to the Gateway.

Built-in routes: OpenAI Responses/Chat, Anthropic Messages, Codex backend.
Gemini is recognized but safely passes through because no Gemini adapter exists.
Custom endpoints are supported and hot-reloaded.

### Bypass precedence

1. global bypass host
2. application `bypass_all`
3. endpoint bypass (host, optional paths)
4. application `bypass_llm` on an LLM endpoint
5. known LLM endpoint -> Gateway
6. unknown endpoint -> passthrough

```bash
./scripts/routerctl.sh policy show
./scripts/routerctl.sh policy set <applicationId> bypass_llm
```

Configuration: `config/policy.json` (`global_bypass_hosts`,
`bypass_endpoints`, `applications`).

### Passthrough behavior

- **Before TLS**: unknown/bypassed hosts are raw CONNECT tunnels; no MITM.
- **After TLS, unsupported HTTP**: original method/headers/body are forwarded
  by mitmproxy; `request_modified=false`.
- **Unsupported WebSocket**: an unknown `Sec-WebSocket-Protocol` is passed
  through instead of being forced through the JSON gateway.
- **Never**: replay a request already accepted upstream, silently drop unknown
  fields, disable certificate verification, or pretend a terminated TLS
  connection was restored end-to-end.

Logs are metadata-only: decision, reason, host, path, app identity, endpoint
id, `request_modified`, status, timing. No prompts, headers, cookies, tokens.

---

## Process discovery and Console Launch

Socket attribution (`router/process_info.py`):

- local TCP peer port -> `lsof` -> PID;
- `proc_pidpath` -> executable;
- process start time -> PID-reuse guard;
- `Info.plist` -> bundle id; `codesign` -> signing identifier;
- 2s cache; short-lived connections may be `unknown`.

This is **best_effort** and never guesses an app from User-Agent.

Console Launch (`router/launch.py`):

- every launch gets a dedicated loopback proxy port;
- environment `HTTP_PROXY/HTTPS_PROXY/ALL_PROXY`, `NO_PROXY`, and the project
  CA are injected into the child;
- root PID, start time, executable, bundle/signing, redacted args, cwd,
  descendants and status are recorded;
- the dedicated frontend marks traffic `source=console_launch`,
  `confidence=authoritative`, and carries `launchSessionId`.

```bash
./scripts/routerctl.sh launch --name my-agent --cwd "$PWD" -- python3 agent.py
./scripts/routerctl.sh sessions
./scripts/routerctl.sh stop-session <launchSessionId>
```

Child processes that inherit the environment stay associated. Processes that
drop the env or start independent daemons fall back to socket attribution or
Unknown; this is reported, not fabricated.

API:

```text
GET  /api/discovery
PATCH /api/applications/<applicationId>   {"policy":"inherit|bypass_llm|bypass_all"}
GET  /api/endpoints         PUT /api/endpoints
GET  /api/models            PUT /api/models
GET  /api/launch            POST /api/launch
POST /api/launch/<id>/stop
GET  /api/status            GET /api/health
```

The control API binds loopback only and has no remote authentication in this
MVP.

---

## Model selection (deliberately minimal)

`router/model_selection.py` + `config/models.json`:

- default provider/model;
- per-endpoint model;
- per-application model (stable key);
- manual override;
- basic session stickiness;
- only `mock-fast`/`mock-strong` are accepted by the mock Gateway.

There is **no** prompt-difficulty classifier, automatic reasoning-model upgrade,
cost optimizer, historical learning, or extra agent/model call.

---

## Clash / System Proxy coexistence

Tested:

| Scenario | Result |
|---|---|
| Clash running, system proxy ON | **PASS** — upstream 7890, LLM mock, normal HTTPS |
| Clash running, system proxy OFF | **PASS** — explicit upstream 7890 |
| `--upstream none` (direct) | **PASS** — under a running Clash process |
| Clash/TUN process stopped | **NOT TESTED** — do not stop the user's Clash without permission |
| Clash TUN specifically | **NOT TESTED for this ingress** — TUN interfaces exist, IPv4 default is en0 |
| Clash rewrites system proxy | **PASS** — detected as external change; Router yields |
| Clash crash | **PASS with a controlled dummy upstream**; real FlClash crash NOT TESTED |
| Proxy loop | **PASS** — explicit upstream only; port conflict preflight |

SOCKS is snapshotted/restored but **not taken over**. Apps that prefer SOCKS
will bypass this router.

### Important agent compatibility finding

System Proxy alone is not universal:

- Python/urllib/CFNetwork-style clients use it — PASS.
- Codex native WebSocket did not use it without `HTTPS_PROXY`: WS timed out,
  Codex fell back to HTTP, and the HTTP POST was captured. Native WS needs
  Console Launch env or Network Extension.
- Claude Code (Node) did not use it without `HTTPS_PROXY`: direct request got
  403, Frontend saw nothing. With `HTTPS_PROXY` to Frontend, Claude HTTP/SSE +
  tools PASS.

Therefore the reliable product paths are:

1. Console Launch with per-process proxy env + project CA;
2. Network Extension local capture for no-env agents;
3. explicit proxy configuration (not transparent).

---

## Network Extension mode (retained)

The original process-scoped transparent capture is still available:

```bash
./scripts/install.sh
./scripts/start.sh --pid <PID>
./scripts/start.sh --name codex
./scripts/status.sh
./scripts/stop.sh
```

This requires the official `Mitmproxy Redirector` System Extension and a
one-time user approval in System Settings → General → Login Items &
Extensions → Network Extensions. No SIP disable, no re-signing, no approval
bypass.

Codex native Responses WebSocket is supported: the addon forwards the upgrade
to the Gateway; warmup, text, `exec_command`, `function_call_output`,
multi-turn and `response.interrupt` are implemented. See
[CODEX-WS-TEST-REPORT.md](CODEX-WS-TEST-REPORT.md).

TLS trust is explicit: project-local CA with `--cacert`,
`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `CODEX_CA_CERTIFICATE`, or optional
login-keychain trust via `./scripts/trust-ca.sh --yes`. Certificate pinning is
not bypassed.

---

## Tests

```bash
# 78 unit/integration tests
./scripts/test_router_units.sh

# Endpoint / bypass / passthrough matrix, no System Proxy change
./scripts/test_router_endpoint_matrix.sh

# Real System Proxy takeover + restore (requires --yes)
./scripts/test_router_system_proxy.sh --yes

# Launch session
./scripts/test_router_launch.sh

# Legacy Network Extension tests
./scripts/test_curl_local.sh
./scripts/test_codex.sh
./scripts/test_codex_ws_local.sh
./scripts/test_claude.sh
```

Latest results:

- `pytest`: **78 passed**
- Endpoint matrix: **8/8 PASS**
- System Proxy takeover/restore: **6/6 PASS**
- Launch Session: **3/3 PASS**
- Codex transparent local WS: **9/9 PASS**
- Codex explicit proxy: **11/11 PASS**
- Claude local capture: **3/3 PASS**
- curl local acceptance: **19/19 PASS**

Evidence: [docs/evidence/](docs/evidence/).

---

## Safety and privacy

- No persistent Agent Endpoint config change.
- No TLS verification disable, no certificate-pinning bypass, no silent global
  root certificate.
- No real OAuth token/API key/cookie copying; agent tests use isolated
  `CODEX_HOME`/`CLAUDE_CONFIG_DIR` and dummy keys.
- No DYLD injection, process memory modification, private API, or SIP disable.
- System Proxy changes are journaled before the write and restored from a
  complete SCDynamicStore/SCPreferences snapshot.
- External proxy changes are detected and never silently overwritten.
- Gateway/frontend logs are metadata-only.
- Frontend binds loopback only; internal mitmproxy requires a private token.
- Gateway cannot parse/route a request: passthrough, not forced rewriting.

---

## Limitations

1. System Proxy is not honored by Codex native WS / Claude Code without env;
   Console Launch or Network Extension is required.
2. SOCKS takeover is not implemented; PAC/auto-discovery active causes takeover
   refusal.
3. Endpoint path-level bypass requires TLS termination; raw tunnel is impossible
   after TLS is terminated.
4. Gemini is recognized but not mocked; it passes through.
5. Custom/unknown WebSocket frames are not semantically validated; only
   subprotocol-level passthrough and Codex Responses WS are tested.
6. Short-lived connections may not be attributed; shared browser helpers are
   best_effort; interpreter-launched apps need Console Launch for stable
   identity.
7. Real no-Clash, real TUN-specific, real FlClash crash/restart and actual reboot
   are NOT TESTED.
8. No GUI, auto-update, privilege separation, notarized installer, or remote
   control auth.

---

## Layout

```text
router/                     System Proxy router
  endpoints.py              Endpoint Registry (hot reload)
  policy.py                 bypass precedence + app identity
  system_proxy.py           SCDynamicStore/SCPreferences snapshot + networksetup
  frontend.py               system-proxy CONNECT/HTTP frontend
  process_info.py           lsof/libproc attribution
  discovery.py              discovery JSONL + policy view
  launch.py                 AgentLaunchManager + Launch Registry
  recovery.py               journal/watchdog/recover
  control.py                loopback control API + supervisor
  orchestrator.py           takeover/restore/health
  model_selection.py        minimal manual model policy
  cli.py                    routerctl CLI
tools/scproxy.swift         read-only SystemConfiguration helper
config/endpoints.json       endpoint registry
config/policy.json          bypass policy
config/models.json          model selection
addons/llm_interceptor.py   mitmproxy addon (legacy local + system proxy)
gateway/                    mock HTTP/SSE/WebSocket gateway
scripts/                    start/stop/status/install/tests
tests/                      unit/integration + agent fixtures
docs/evidence/              real test evidence
SYSTEM-PROXY-VALIDATION-REPORT.md
PROCESS-DISCOVERY-REPORT.md
BYPASS-COMPATIBILITY-REPORT.md
CODEX-WS-TEST-REPORT.md
FEASIBILITY-REPORT.md
```

## Licensing

MIT for this repository's code. mitmproxy/mitmproxy_rs are MIT; the official
Redirector binaries are signed/notarized by the mitmproxy project (Team ID
S8XHQB96PW) and are not re-signed here. See `THIRD_PARTY_NOTICES.md`.
