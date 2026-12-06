# QioQio v0.8 Unified Architecture — Shared Contracts

This document defines the authoritative interfaces and boundaries for parallel v0.8 development across Antigravity (Maintainer), Codex, and ZCode. Changes to shared contracts require Maintainer coordination before merging.

## 1. Unified Monorepo Layout & Crate Naming

Root workspace (`Cargo.toml`, `resolver = "3"`, `edition = "2024"`, `rust-version = "1.98"`, `rust-toolchain.toml` = `1.100.0`):

| Layer | Path | Package Name | Lib / Bin | Role |
|---|---|---|---|---|
| Harness Microkernel | `crates/core` | `qioqio-core` | `qioqio_core` | Frozen engine, `EventEnvelope`, `LlmProvider`, `PluginManager`, `ToolRegistry` |
| Harness Runtime | `crates/{llm,sandbox,tools,adapters,plugins,profiles,evals}` | `qioqio-*` | `qioqio_*` | LLM providers, sandboxes, tools, ACP/MCP adapters, M01–M13 plugins, profiles, evals |
| Harness Session Host | `crates/daemon` | `qioqio-daemon` | `qioqio_daemon` (lib) | `DaemonSessionHost`, `MultiSessionManager` (unique owner), IPC/WS/stdio NDJSON transport |
| Unified Service Root | `crates/qioqiod` | `qioqiod` | `qioqiod` (lib + bin) | Single product composition root hosting Harness (`MultiSessionManager`) + Gateway (`qioqio-gateway-daemon`) on demand |
| Rust CLI | `crates/cli` | `qioqio-cli` | `qioqio-harness` (bin) | Standalone & daemon-attach CLI + `iocraft` TUI + plain REPL |
| GPUI Desktop | `crates/desktop` | `qioqio-desktop` | `qioqio-desktop` (bin) | GPUI (`gpui-kit 0.11.0`) workbench |
| Gateway Contracts/Core | `gateway/crates/qioqio-contract` | `qioqio-contract` | `qioqio_contract` | Versioned DTOs, `PortsConfig`, error envelopes (zero internal deps) |
| Gateway Config/Meta | `gateway/crates/qioqio-core` | `qioqio-gateway-core` | `qioqio_gateway_core` | Gateway `AppConfig`, `Error`, `DAEMON_API_REVISION` (aliased as `qioqio-core` inside gateway crates) |
| Gateway Engine | `gateway/crates/{qioqio-policy,qioqio-capture,qioqio-gateway,qioqio-platform}` | `qioqio-*` | `qioqio_*` | Policy evaluator + golden fixtures, capture, TLS/HTTP/WS proxy, OS proxy transaction/keychain |
| Gateway Subsystem | `gateway/crates/qioqio-daemon` | `qioqio-gateway-daemon` | `qioqio_gateway_daemon` + `qioqio-daemon` (bin) | Control API (`127.0.0.1:18082`), Gateway/Frontend/Policy supervisor, browser pairing |
| Gateway Ops CLI | `gateway/crates/qioqio-cli` | `qioqio-gateway-cli` | `qioqio_gateway_cli` + `qioqio-cli` (bin) | Control API ops CLI & `ca init` |
| Browser Extension | `gateway/extension/` | — | MV3 JS | Web AI tool bridge (`bun test`) |
| Legacy Tauri Shell | `gateway/app/src-tauri` | `qioqio-app` | excluded on Linux | macOS-only dashboard archive; retired only after GPUI parity |

## 2. Data Ownership & Authority Contract (D12)

| Domain | Single Authority | Invariants |
|---|---|---|
| Provider / Account / Model | Gateway `ProviderRegistry` + `ModelCatalog` (migrating Harness auth into shared reader) | No dual writable authority after migration; unknown prices/usage never fabricated |
| Credentials | OS Keychain (`qioqio-platform::keychain` + `ScopedCredentialReader`) | Plaintext secrets never written to `events.jsonl`, logs, error messages, or git worktrees |
| `AgentSession` / Messages / Tools | Harness `JsonlTreeEventLog` + `.head` sidecar | Single active owner per `SessionId` enforced by `MultiSessionManager` |
| `AcpSession` / Delegation | `AcpAgentAdapter` + `m11` orchestrator | Stable Harness `TaskId` != transient external `AcpSessionId`; queued per session owner |
| `RouteSession` / Affinity | Gateway `qioqio-gateway-daemon` | Never conflated with `AgentSession` |
| Usage & Cost | Correlated by request/call ID with explicit source (`reported` / `estimated` / `unknown`) | Native + external ACP + Gateway tap must not double-count |
| Permissions / Approvals | Shared approval surface; Harness tool-level HITL + Gateway capability policy | Stricter effective constraint always wins; fail-closed default; Agent cannot disable safety base |
| Browser Conversation | `ext:<origin>:<tabId>` in Gateway extension bridge | Explicit user approval before exposing local workspace data |

## 3. Unified Daemon (`qioqiod`) Composition Contract (M2)

- **Subsystem Independence**: `qioqiod` supports `SubsystemMode::HarnessOnly`, `SubsystemMode::GatewayOnly`, and `SubsystemMode::Unified`.
  - Starting Harness/CLI MUST NOT require Gateway network takeover or CA installation.
  - Starting Gateway MUST NOT spin up an Agent Loop.
- **Unique Session Ownership**: `qioqio_daemon::MultiSessionManager` maps `SessionId -> Arc<DaemonSessionHost>`. Attempting to register an already-active `SessionId` MUST fail with `DaemonError::AddressInUse` / conflict error rather than allowing dual writers.
- **Protocol Reuse**: Keep Harness NDJSON/WS session frames (`PROTOCOL_VERSION = 1`) and Gateway HTTP/SSE Control API (`DAEMON_API_REVISION = 15`) co-hosted under one `qioqiod` process before any wire unification.
- **Disconnect vs Cancel**: Client socket disconnect triggers detach only; task execution stops ONLY on explicit `CancelCurrentTurn` or `ShutdownDaemon`.

## 4. Native Streaming Contract (B1)

1. **Provider Layer**: EVERY `LlmProvider` wrapper in the production stack MUST implement `LlmProvider::stream()` cleanly without silently falling back to `complete()`:
   - `GenaiLlmProvider` (done)
   - `ContentPolicyFilterProvider` (**MUST ADD** `stream()` override — currently falls back to `complete()`!)
   - `PrefixStabilityGuard` (done — verify error/retry behavior)
   - `FailoverProviderPool` (done — verify no duplicate partial stream concatenation on retry!)
   - `MockLlmProvider` (done — add multi-chunk test helper if needed)
2. **Engine Layer (`crates/core/src/engine.rs`)**:
   - Replace direct `provider.complete(r)` in `run_agent_loop` with streaming consumption via `provider.stream(r)` while keeping `PluginManager::dispatch_model_call` (`wrap_model_call`), `before_model`, `after_model`, and `PrefixStabilityGuard` 100% functional.
   - Surface incremental `LlmStreamChunk::{TextDelta, ReasoningDelta, ToolCallDelta}` via an optional non-blocking stream sink on `ExecutionContext` / `EngineConfig` (no second parallel event log; `EventPayload::ModelResponse` is still committed **exactly once** after stream completion and `after_model` validation).
   - Never execute incomplete tool call arguments; only dispatch tools from finalized `LlmResponse::tool_calls`.
   - Cancellation mid-stream MUST abort consumption cleanly without committing a bogus completed `ModelResponse`.
   - Retry/failover MUST reset transient stream buffer before re-emitting or fail before first delta (no stitched duplicate outputs).
3. **CLI / UI Bridge (`crates/cli/src/interactive/` & `crates/cli/src/ui_core/`)**:
   - Forward native `TextDelta` / `ReasoningDelta` / `ToolCallDelta` into `ControllerEvent` -> `UiEvent::StreamingDelta(...)`.
   - Preserve all existing `e2e_delta_modes_swarm` (27/27) and replay consistency invariants.

## 5. Real ACP & Bootstrap Contract (C1 / A2)

1. **Reuse Existing Stack**: Build strictly on `crates/adapters/src/acp/`, `crates/plugins/src/m11_multi_agent_orchestrator/`, `crates/tools/src/subagent.rs`, and `crates/cli/src/wiring/acp_exec.rs`. Do NOT introduce `acpx` as a runtime dependency and do NOT rewrite the ACP host.
2. **Selective Harvest from `backup/h-wip-stash-7ab761f`**: Inspect `crates/adapters/src/acp/persistent.rs` and `crates/adapters/src/codex_app_server.rs` from `backup/h-wip-stash-7ab761f` before designing persistent session/Codex support; port only verified, cleanly tested pieces.
3. **Real Target Adapters Verified on Host**:
   - `claude-agent-acp` (`/home/hunter/.nvm/versions/node/v24.22.2/bin/claude-agent-acp`)
   - `pi-acp` (`/home/hunter/.nvm/versions/node/v24.22.2/bin/pi-acp`)
   - `codex` (`codex app-server` / `codex exec`)
4. **Honest Evidence**: Offline `mock_acp_agent.py` (12/12) is regression-only. Real ACP interop requires sanitized logs of real session creation, multi-turn prompt, cancellation/cleanup, permission handling, and real repo diff + build/test + failure retry loop in a temporary git copy.

## 6. GPUI Real Wiring & M4 Product Design Gate Contract (D1–D3 / Future M4)

- Replace `crates/desktop/src/state/mock_engine.rs` (`spawn_mock_turn_stream`) and `crates/desktop/src/infra/http_client.rs` mock paths with:
  1. Real Harness session transport via `qioqio-daemon` client (`attach_session` / `DaemonClient` or `qioqiod` local IPC), consuming real `ServerFrame::EventDelta` & `PendingHitl`.
  2. Real Gateway Control API client (`127.0.0.1:18082` + 0600 Bearer token) for Provider CRUD + health/usage (first migrated Dashboard slice).
- Desktop SQLite (`DesktopDb`) becomes UI cache/preferences only — NEVER a competing source of truth against Harness `JsonlTreeEventLog` or Gateway `ProviderRegistry`.
- **M4 Unified Desktop Future Product Design & Tauri Removal Gate (recorded 2026-12-05; does NOT alter current priority or start independent UI refactoring now)**:
  1. Before formal M4 Unified Desktop UI expansion begins, first establish QioQio's overall visual direction, information architecture (IA), lightweight Design System, and shared GPUI component specification.
  2. Execute Tauri Dashboard migration, GPUI real-data wiring, and overall UI visual refinement as **one unified product design process** (avoid migrating first and rewriting UI afterward).
  3. Completely **remove Tauri dependencies** (and retire the legacy Tauri shell once parity & platform verification pass) during M4 so Tauri is never carried forward into future releases.

## 7. Compliance & Anti-Abuse Redline Contract (Non-Negotiable)

QioQio strictly prohibits implementing, shipping, or enabling reverse-proxy / credential-extraction adapters for any service or subscription flow explicitly classified as abuse or a Terms of Service violation by its official vendor:

1. **Antigravity Reverse Proxy Explicitly Forbidden**:
   - NEVER reverse-proxy Google Antigravity private endpoints (e.g. `v1internal:*`), NEVER embed or reuse Antigravity's private OAuth `clientSecret`, NEVER extract Antigravity IDE/CLI local OAuth tokens or keyring sessions to expose an OpenAI/Anthropic-compatible API relay, and NEVER spoof official Antigravity client headers/fingerprints.
   - Only official, sanctioned integration is permitted: invoking the local official `agy acp` protocol directly under `Integrations -> ACP Coding Agents` (`acp:antigravity`).
2. **Other Explicitly Prohibited Abuse Patterns**:
   - **Subscription-to-API Reverse Proxying / Account Pooling**: Turning personal coding/chat subscriptions (Antigravity, Claude Code subscription OAuth, Cursor, ZCode, WorkBuddy, etc.) into third-party API relays or multi-user shared token pools.
   - **Local Client Credential / Session Theft**: Reading or decrypting third-party desktop/CLI local SQLite databases, encrypted credential stores, or private session files to replay requests outside the official client.
   - **Embedded Secret / Client Spoofing**: Hardcoding third-party official client secrets or MITM-tampering with official login/token exchange flows.
3. **Desktop UI Presentation Rule**:
   - In `Resources -> Providers & Accounts` (Provider templates & Subscription Accounts), abuse-blocked reverse-proxy entries (including Antigravity reverse proxy and analogous vendor-prohibited subscription relays) MUST be rendered in a permanent **`disabled`** state with hover tooltip **`QioQio 不支持滥用`**.
   - They MUST NOT be clickable, configurable, or bypassable via UI flags or hidden settings.
