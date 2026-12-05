# QioQio v0.8 Unified Architecture — Status & Verification Ledger

Updated: 2026-12-05 | Maintainer: Antigravity | Integration Branch: `qioqio_v08_unified_architecture`

## 1. Rollback Anchors & Protected Assets

| Repo | Ref / Branch | Commit SHA | Meaning |
|---|---|---|---|
| `qioqio-harness` (H) | `backup/h-main-971a2ec` | `971a2ec3163a0860ded77927331ea05e96db1ddd` | Clean `main` after GPUI Desktop (`add_desktop_crate_gpui`) merge |
| `qioqio-harness` (H) | `backup/h-wip-stash-7ab761f` | `7ab761f7cdea509552dc5ca5727ad76e1b0feeda` | Anchors `stash@{0}` (`wip-before-merge-add_desktop_crate_gpui`: 144 tracked files + untracked tree `c39c2589`, incl. `acp/persistent.rs`, `codex_app_server.rs`, `codex_oauth.rs`, `workflow/`) |
| `qioqio` (G) | `backup/g-main-bd4b617` | `bd4b617d366f9f251fb4a174d461ef7c98f0b357` | Upstream `origin/main` (`git@github.com:Huanxing-Lab/QioQio.git`) before subtree import |

Untouched & preserved:
- `H/main`, `H/stash@{0}`, all `H` tags (`v0.1.0`..`v0.7.6`), `G/main`, `G/.plist` (untracked local launchd template), and all remotes.

## 2. Incremental Deltas vs 2026-12-04 Technical Audit

1. **GPUI Desktop (`crates/desktop`) is committed & merged into `H/main` (`971a2ec`)**: No longer untracked WIP. `cargo test -p qioqio-desktop` passes 14/14.
2. **Historical 144-file WIP is in `stash@{0}` (`7ab761f`)**: Protected by `backup/h-wip-stash-7ab761f`. Not blindly merged into v0.8 because it caused the 4 historical `e2e_delta_modes_swarm` failures and contains experimental CLI gateway/workflow code overlapping `gateway/`. Proven components (`acp/persistent.rs`, `codex_app_server.rs`, `codex_oauth.rs`) will be selectively harvested in C1 / M5 with clean tests.
3. **`e2e_delta_modes_swarm` is 100% GREEN on `971a2ec`**: Verified `27 passed / 0 failed` (the 4 audit failures belonged exclusively to the stashed WIP tree).
4. **Release Tags & Remotes**: `H` has local tags up to `v0.7.6` (`v0.7.0` at `27dcb4b`, `v0.7.5` at `e17e5c2`, `v0.7.6` at `0d90de0`), workspace `Cargo.toml` version is `0.7.0`, and `H` has no git remote configured. `G` has remote `origin` (`Huanxing-Lab/QioQio.git`) and no tags.
5. **Toolchain Convergence**: `rustc 1.100.0` (pinned by `G` for `wreq 0.16.4`, MSRV 1.98) compiles all 11 `H` crates AND all 8 `G` crates with 0 errors in one unified workspace (`rust-toolchain.toml` pinned at repo root).
6. **G `control_api` Flake Root-Caused**: Identified the previously truncated 1/52 failure: `stage08_network_watchdog_quic_pinning_upstream_and_attribution_end_to_end` (`gateway/crates/qioqio-daemon/tests/control_api.rs:4693`) expects `"dns_failed"` for `socks5://nonexistent.qioqio.invalid:1080`, which can return `"timeout"` depending on host DNS resolver latency. Assertion intentionally left intact.
7. **Hidden Native Streaming Blocker Discovered**: `crates/llm/src/policy_filter.rs` (`ContentPolicyFilterProvider`) wraps `GenaiLlmProvider` in production (`crates/cli/src/wiring/llm.rs:262`) and does **not** override `LlmProvider::stream()`, silently falling back to `complete()`. Recorded in B1 contract.
8. **Real Local ACP Adapters Confirmed**: Machine has `claude` (`2.1.335`), `claude-agent-acp` (`~/.nvm/versions/node/v24.22.2/bin/claude-agent-acp`), `pi` (`1.6.1`), `pi-acp` (`~/.nvm/versions/node/v24.22.2/bin/pi-acp`), and `codex` (`0.172.0`, with `codex app-server`). `acpx` is not installed.
9. **Unified `rustls` Feature Unification Resolved**: Combining `qioqio-desktop` (`reqwest` `aws-lc-rs`) and `qioqio-gateway` (`rustls` `ring`) caused `rustls 0.23` ambiguous default `CryptoProvider` panics in 7 gateway TLS tests. Resolved cleanly via `qioqio_gateway::tls::ensure_crypto_provider()` (`ring` default install); `qioqio-gateway --lib` now passes 173/173.

## 3. Milestone Tracker

| Milestone | Status | Verified Evidence |
|---|---|---|
| M0 Stabilize (A0) | **DONE** | Backup refs anchored; `e2e_delta_modes_swarm` 27/27 green on `971a2ec`; `rustc 1.100.0` pinned; CI workflow added |
| M1 Bootstrap (C1 / A2) | **DONE (VERIFIED)** | Real `claude-agent-acp` v0.113.0 (`haiku`) & `pi-acp` v0.0.35 (`glm-5.3`) verified end-to-end; external ACP M07 stop-retry loop (`3ae969e`) & self-hosted `compute_replay_stats` fix (`935e410`) landed; ZCode C1 (`21ec892` + `3597251`, merged `3227e7c`) landed persistent single-owner ACP worker (`acp/persistent.rs`), cancel-race guard, graceful 4s teardown, sanitized capability snapshots, 5 offline tests (`part_g.rs`), and 5-turn real `claude-agent-acp` persistent fail->same-session-retry->pass proof. Cross-module ACP usage deduplication verified in `compute_replay_stats`. |
| M2 Unified Core (A1 / C2 / C3 / C4) | **UNIFIED CORE + AUTH + DOCTOR VERIFIED** | Full G history imported under `gateway/` (`090d127`); 20-crate workspace builds cleanly; `MultiSessionManager` + `qioqiod` unified composition root + `host_session()` + `HostedSessionsSnapshot` verified; ZCode C2 (`d8a0568`, merged `350942c`) landed Gateway read-through `GatewayAuthority`, one-way rollback-safe `migrate_gateway`, and `persistent_session` profile wiring; ZCode C3 (`2cb1ddd`, merged `5a7ebdd`) landed `qioqio-harness auth status/migrate-gateway` + live `qioqiod` Gateway read-through E2E; ZCode C4 (`8c43a5b`, merged `1a49b02`) landed unified `qioqio-harness doctor [--json]` covering Auth authority, `qioqiod` hosted sessions snapshot, and ACP adapter readiness (`e2e_doctor_unified` 3/3, `doctor` lib 12/12, 0 clippy errors). |
| M3 Native Agent (B1 / B2 / B3 / B4) | **CORE COMPLETE (OFFLINE VERIFIED)** | Codex B1 (`2e5f4d2`, merged `1328803`) landed native streaming (`TextDelta`/`ReasoningDelta`/`ToolCallDelta` -> `UiEvent::StreamingDelta`, `ContentPolicyFilterProvider::stream()`, streaming redaction). Codex B2 (`241b14f`, merged `2df32b6`) landed multi-endpoint `provider/model` failover, CJK/JSON token estimation + `EngineConfig::compaction_token_threshold`, and `ComposerCore` extended-grapheme editing. Codex B3 (`7108379`, merged `0fa2433`) wired `model.compaction_token_threshold` into `qioqio-profiles` + CLI/eval/interactive runtime and landed headless `chat --print --output-format stream-json` NDJSON streaming with cross-chunk secret redaction. Codex B4 (`d099f74`, merged `6d0b694`) landed `evals/v08_regression_suite.json` (ordered `ExpectedTrajectoryEvent` verification for token compaction & M07 self-heal, `Pass@1 = 1.0`) and TUI `UiEvent::ClearStreamingPreview` + post-cancel late-delta suppression (`51` evals, `11` headless UI, `30` e2e, 0 clippy errors). Online real-model streaming smoke still pending. |
| M4 Unified Desktop (D1 / D2 / D3) | **DASHBOARD PARITY + LIVE SESSIONS WIRED** | D1 wired live `qioqiod` transport (`DesktopConfig` + 0600 token file, `HarnessSessionBridge` FollowUp/HITL/Cancel, Settings live Gateway Providers CRUD). D2 (`ae3dba1`) landed atomic `HostedSessionsSnapshot` (`qioqiod-sessions.json`, 0600, zero secrets), `unhost_session()`, typed `UsageReport`/`RequestsPage` monitor, and Hosted Session Switcher. D3 landed `SettingsTab::Gateway` (live `RuntimeStatus`, Policy Rules toggle via `PATCH /api/rules/{id}`, and Shared Approval Surface for pending Gateway capability approvals via `/api/capabilities/approvals/{id}/decide`), startup auto-discovery, and Sidebar Live `qioqiod` Sessions strip. Verified 43/43 tests across `qioqio-daemon`, `qioqiod`, and `qioqio-desktop` (0 clippy errors). |
| M5 AI Infrastructure (B2 / C2 / C3 / C4) | **CORE INFRA VERIFIED** | Unified Gateway `providers.json` + OS Keychain read-through authority, one-way `auth migrate-gateway` CLI with rollback safety, multi-endpoint `provider/model` failover, and unified `doctor --json` diagnostics landed and verified; real macOS Keychain & online multi-provider smoke remain pending target-env testing. |
| M6–M7 | **PLANNED (v0.9 / v1.0+)** | Follow v0.8 RC release & M4 Design-First Gate |

## 4. Unverified / Known Limitations (Honest Disclosure)

- **Real LLM API & Real ACP Delegation**: **User authorized (2026-12-05)** using cheapest models. Verified live against `claude-agent-acp` v0.113.0 (`haiku`) and `pi-acp` v0.0.35 (`glm-5.3`). Note: `pi-acp` v0.0.35 reported `input_tokens` only (`output_tokens: 0`). `codex app-server` real delegation remains pending C1.
- **GPUI Desktop GUI Launch**: Headless Linux environment has no display server; only compile + unit tests verified so far.
- **macOS Tauri Shell (`gateway/app/src-tauri`)**: Excluded from cross-platform workspace default build because `RunEvent::Reopen` is macOS-only; preserved intact for macOS verification until GPUI achieves parity.
- **Linux Host `qioqio-platform` Loopback Cache Test**: `socket_process::tests::macos_resolver_live_loopback_uses_zero_ps_and_hits_caches` fails on Linux (`netstat_calls`: left `2` vs right `1`; 92/93 other `qioqio-platform` tests pass). Assertion kept intact pending Linux socket-attribution parity.
- **Real OS System Proxy Takeover**: Not tested on live host network settings (policy/transaction unit & fake-backend tests only).
