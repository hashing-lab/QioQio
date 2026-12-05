# QioQio v0.8 — Parallel Task Cards

All write tasks MUST run in an isolated git worktree/branch branched from the recorded base SHA. Maintainer (Antigravity) owns serial integration, contract alignment, and post-merge re-verification.

---

## Completed & Integrated Tasks (Batch 1 & Batch 2)

| Task | Owner | Worker Commit(s) | Merge Commit on `qioqio_v08_unified_architecture` | Summary |
|---|---|---|---|---|
| `B1` | Codex | `2e5f4d2` | `1328803` (+ `3371c89` clippy polish) | Native `LlmProvider::stream()` end-to-end pipeline, `ContentPolicyFilterProvider::stream()`, streaming secret redaction |
| `C1` | ZCode | `21ec892`, `3597251` | `3227e7c` (+ `abf9c1c` replay usage dedup) | Persistent single-owner ACP worker (`acp/persistent.rs`), cancel-race guard, 4s graceful teardown, sanitized capability snapshots, 5-turn real `claude-agent-acp` fail->retry->pass proof |
| `B2` | Codex | `241b14f` | `2df32b6` | Multi-endpoint `provider/model` failover, CJK/JSON token estimation + `EngineConfig::compaction_token_threshold`, `ComposerCore` extended-grapheme editing |
| `C2` | ZCode | `d8a0568` | `350942c` | Gateway read-through `GatewayAuthority` (`providers.json` + OS Keychain -> legacy `credentials.toml`), one-way rollback-safe `migrate_gateway`, `persistent_session` profile schema & wiring |
| `B3` | Codex | `7108379` | `0fa2433` | Profile `model.compaction_token_threshold` schema/validation/runtime wiring + headless `chat --print --output-format stream-json` NDJSON real-time streaming with cross-chunk secret redaction |
| `A0/A1/A2/D1/D2/D3` | Antigravity | `090d127`..`0a777be` | direct on integration branch | Rollback anchors, 20-crate unified monorepo, `MultiSessionManager` + `qioqiod` + atomic `HostedSessionsSnapshot`, real ACP M07 retry + self-hosted bugfix, GPUI Desktop live `qioqiod` + Gateway Providers/Usage/Rules/Shared Approvals + Sidebar live session auto-discovery |

---

## Batch 3 — Active Parallel Task Cards

### Task Card B4 — Codex (Recommended): v0.8 Evals Regression Expansion & TUI Streaming/HUD Polish (M3 / M6)

- **Task ID**: `B4`
- **Owner**: Codex (independent implementation; Antigravity integrates & verifies)
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after B3 merge)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-b4-evals-and-tui-streaming-polish`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §4 & `05-ROADMAP.md` M3 / M6

#### Objective & Acceptance Criteria
1. **Expand Offline v0.8 Eval Regression Suite (`evals/` + `crates/evals/`)**:
   - Add a dedicated offline v0.8 regression suite `evals/v08_regression_suite.json` (plus minimal overlay/mock assets under `evals/overlays/` and `evals/mocks/`) that exercises:
     - Token-budget compaction (`model.compaction_token_threshold`) over a multi-turn CJK/JSON tool trajectory, proving the task still completes and verifies cleanly.
     - Structured multi-step tool + M07 verifier self-heal with `qioqio-harness eval --suite evals/v08_regression_suite.json --json` exiting `0` with `Pass@1 == 1.0`.
   - Clean up the 2 unused dependency warnings in `crates/evals/Cargo.toml` (`qioqio-adapters`, `qioqio-plugins`) and 1 in `crates/tools/Cargo.toml` (`ignore`) if confirmed unused across all targets.
2. **Interactive TUI Native Streaming & HUD Preview Polish (`crates/cli/src/ui_core/`, `crates/cli/src/ui_iocraft/`)**:
   - Audit `UiCore` (`crates/cli/src/ui_core/controller*.rs`) and `iocraft` rendering for live `StreamingDelta` (`ReasoningDelta`, `TextDelta`, `ToolCallDelta`) -> final `TurnCompleted` commit transitions and mid-turn cancellation cleanup (no stale/duplicated streaming preview buffers).
   - Add deterministic headless tests in `crates/cli/tests/headless_ui_core_tests.rs` (or `crates/cli/src/ui_core/`) verifying:
     1) Incremental `ReasoningDelta` + `TextDelta` + `ToolCallDelta` preview updates and clean promotion to finalized turn without duplicate text.
     2) Mid-stream cancellation clears transient streaming preview cleanly and preserves subsequent turns.

#### Code Anchors & Boundaries
- **In Scope**: `evals/`, `crates/evals/`, `crates/tools/Cargo.toml` (unused `ignore` cleanup only), `crates/cli/src/ui_core/`, `crates/cli/src/ui_iocraft/`, `crates/cli/tests/headless_ui_core_tests.rs`.
- **Out of Scope**: Do NOT modify `crates/cli/src/auth/`, `crates/cli/src/commands/`, `crates/cli/src/main.rs` (C3 boundary), `crates/desktop/`, `crates/qioqiod/`, `crates/daemon/`, `gateway/`, or root `Cargo.toml`.

#### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo clippy -p qioqio-evals -p qioqio-tools -p qioqio-cli --no-deps --all-targets -- -D warnings
RUSTC_WRAPPER="" cargo test -p qioqio-evals
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test headless_ui_core_tests --test e2e_delta_modes_swarm
RUSTC_WRAPPER="" cargo run -p qioqio-cli -- eval --suite evals/v08_regression_suite.json --json
```

---

### Task Card C3 — ZCode (Recommended): `auth` CLI Migration UX & Live `qioqiod` Gateway-to-Harness Read-Through Integration Test (M2 / M5)

- **Task ID**: `C3`
- **Owner**: ZCode (independent implementation; Antigravity integrates & verifies)
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after Batch 2 verification commit)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-c3-auth-cli-and-live-gateway-sync`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §2 (Data Ownership — D12)

#### Objective & Acceptance Criteria
1. **Safe User-Facing CLI Commands for Unified Auth (`crates/cli/src/auth/` + CLI dispatch)**:
   - Add an `auth` subcommand family to `qioqio-harness` (or minimal `Commands::Auth(AuthArgs)` with subcommands `status` and `migrate-gateway`):
     - `qioqio-harness auth status [--json]`: shows active credential authority (`gateway` vs `legacy_fallback`), resolved Gateway home path, registered provider IDs, and presence flags (`has_key: bool`) — **zero plaintext secrets ever printed**.
     - `qioqio-harness auth migrate-gateway [--dry-run | --apply] [--json]`: defaults to `--dry-run` (safe preview via `plan_migration`); requires explicit `--apply` to execute `apply_migration` and prints sanitized migration summary (imported metadata, written keys, preserved keys, skipped entries, plus reminder that legacy `credentials.toml` was not deleted).
   - Keep `crates/cli/src/main.rs` edit strictly localized to the `Some(Commands::Auth(args))` match arm so it does not conflict with B3's `run_chat_or_print` changes.
2. **End-to-End Integration Test: Live `qioqiod` Gateway Control API <-> Harness `GatewayAuthority`**:
   - Add an integration test in `crates/cli/tests/` (using an ephemeral temp `QIOQIO_HOME` + in-process `qioqiod` / `qioqio-gateway-daemon` on ephemeral loopback ports + `FakeKeychain` or local test config, NEVER touching the user's real `~/.qioqio` or real OS Keychain):
     - Register a provider via live Gateway Control API (`POST /api/providers`) -> verify Harness `GatewayAuthority` reads the exact `base_url` / `protocol` immediately from `providers.json`.
     - Verify `auth migrate-gateway --dry-run --json` and `--apply --json` round-trip cleanly with zero secret leakage in stdout/stderr.

#### Code Anchors & Boundaries
- **In Scope**: `crates/cli/src/auth/`, `crates/cli/src/commands/` (only adding `AuthArgs` / `Commands::Auth`), `crates/cli/src/main.rs` (only adding `Commands::Auth` match arm), `crates/cli/tests/` (new integration test file).
- **Out of Scope**: Do NOT modify `crates/profiles/`, `crates/core/`, `crates/llm/`, `crates/cli/src/interactive/`, `crates/cli/src/wiring/engine.rs`, `crates/desktop/`, `crates/qioqiod/`, or `gateway/` business logic.

#### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo clippy -p qioqio-cli --no-deps --all-targets -- -D warnings
RUSTC_WRAPPER="" cargo test -p qioqio-cli --lib auth
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test e2e_delta_modes_swarm
```

---

### Task Card D2 — Antigravity (Mainline): Unified `qioqiod` Control Surface & GPUI Desktop Dashboard Parity (Usage/Monitor + Session Picker) (M2 / M4)

- **Task ID**: `D2`
- **Owner**: Antigravity (Maintainer mainline, zero overlap with B3 & C3)
- **Scope**:
  1. **GPUI Desktop Live Usage & Request Monitor (`crates/desktop/`)**:
     - Wire `AgentHttpClient::fetch_usage_summary()` to live `GET /api/usage` and `GET /api/providers` on `qioqiod`, surfacing real provider health, token/request counts, and latency metrics in GPUI (`SettingsModal` / `DevPanel` Inspector tab) without fabricating unknown costs.
  2. **Unified `qioqiod` Harness Session Discovery Bridge (`crates/qioqiod/` + `crates/desktop/`)**:
     - Add a clean programmatic & HTTP-ready snapshot API on `UnifiedDaemonRuntime` (`hosted_sessions_json()` / optional local management handle) and wire GPUI Desktop's `Sidebar` / `DevPanel` to list and attach to live hosted `qioqiod` Harness sessions (switching threads cleanly between hosted sessions).
  3. **End-to-End Integration Tests (`crates/qioqiod/tests/` + `crates/desktop/tests/qioqiod_wiring.rs`)**:
     - Verify multi-session hosting + usage summary fetch + live thread switching against a real `UnifiedDaemonRuntime` instance.
