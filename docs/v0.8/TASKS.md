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
| `A0/A1/A2/D1` | Antigravity | `090d127`..`3b5fee8` | direct on integration branch | Rollback anchors, 20-crate unified monorepo, `MultiSessionManager` + `qioqiod`, real ACP M07 retry + first self-hosted bugfix, GPUI Desktop live `qioqiod` + Gateway CRUD wiring |

---

## Batch 3 — Active Parallel Task Cards

### Task Card B3 — Codex (Recommended): Profile Compaction Threshold Wiring & Headless `stream-json` Output (M3)

- **Task ID**: `B3`
- **Owner**: Codex (independent implementation; Antigravity integrates & verifies)
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after Batch 2 verification commit)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-b3-stream-json-and-compaction-profile`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §4 & `05-ROADMAP.md` M3

#### Objective & Acceptance Criteria
1. **Profile & CLI Wiring for `compaction_token_threshold`**:
   - Add optional `compaction_token_threshold: Option<u64>` (default `None`) to `ModelDefaultsConfig` in `crates/profiles/src/schema/model_roles.rs` (preserving `#[serde(deny_unknown_fields)]` and validation in `validate.rs`, rejecting `Some(0)` cleanly).
   - Wire `profile.model.compaction_token_threshold` into `EngineConfig::compaction_token_threshold` across CLI/interactive/eval construction points (`crates/cli/src/wiring/`, `crates/cli/src/interactive/turn_exec.rs`) so users and `--set model.compaction_token_threshold=...` can activate token-budget compaction without code changes.
   - Add unit tests in `qioqio-profiles` and `qioqio-cli` confirming profile TOML parsing, `Some(0)` validation rejection, and runtime propagation into `EngineConfig`.
2. **Headless Real-Time `stream-json` Output Format**:
   - Extend `PrintOutputFormat` (`crates/cli/src/commands/`) with `StreamJson` (`--output-format stream-json`) for `chat --print` (and optionally `run --stream-json` or matching flag if minimal and non-breaking).
   - Emit line-delimited JSON (NDJSON) events to `stdout` as native streaming deltas arrive (`text_delta`, `reasoning_delta`, `tool_call_delta`, `final_result`), keeping diagnostics on `stderr` and applying existing secret redaction so credentials never leak to `stdout`.
   - Preserve existing `--output-format text` and `--output-format json` behavior unchanged.
   - Add deterministic local-SSE / mock integration tests verifying incremental NDJSON lines are flushed before final result and parse cleanly.

#### Code Anchors & Boundaries
- **In Scope**: `crates/profiles/src/schema/{model_roles.rs,validate.rs}`, `crates/cli/src/commands/`, `crates/cli/src/main.rs` (only `run_chat_or_print` / `PrintOutputFormat` handling), `crates/cli/src/wiring/engine.rs` (or run wiring), `crates/cli/src/interactive/turn_exec.rs`, and corresponding tests.
- **Out of Scope**: Do NOT modify `crates/cli/src/auth/` (owned by C3), `crates/desktop/`, `crates/qioqiod/`, `gateway/`, `crates/adapters/`, or root `Cargo.toml` workspace membership.

#### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo clippy -p qioqio-profiles -p qioqio-core -p qioqio-llm -p qioqio-cli --no-deps --all-targets -- -D warnings
RUSTC_WRAPPER="" cargo test -p qioqio-profiles -p qioqio-core -p qioqio-llm
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test e2e_delta_modes_swarm --test headless_ui_core_tests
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
