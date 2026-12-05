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
| `C3` | ZCode | `2cb1ddd` | `5a7ebdd` | `qioqio-harness auth status` & `auth migrate-gateway` CLI commands (zero plaintext secret output) + `QIOQIO_KEYCHAIN_FILE` opt-in + live `qioqiod` Gateway Control API -> `GatewayAuthority` read-through E2E (`e2e_auth_gateway_live`) |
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

### Task Card C4 — ZCode (Recommended): Unified `doctor --json` Diagnostics (Auth + `qioqiod` Sessions + ACP Adapters) (M2 / M5)

- **Task ID**: `C4`
- **Owner**: ZCode (independent implementation; Antigravity integrates & verifies)
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after C3 verification commit)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-c4-unified-doctor`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §2 & §3

#### Objective & Acceptance Criteria
1. **Upgrade `qioqio-harness doctor [--json]` to Reflect the Unified v0.8 Stack**:
   - Add `--json` flag to `DoctorCliArgs` (`crates/cli/src/commands/extra.rs`) and dispatch cleanly in `crates/cli/src/main.rs` (`Some(Commands::Doctor(args))`).
   - Extend `crates/cli/src/interactive/doctor/` to produce both structured JSON (`DoctorReport`) and human-readable text covering three unified v0.8 health surfaces (with **zero plaintext secrets**):
     1) **Unified Credential Authority**: active authority (`gateway` vs `legacy_fallback`), Gateway home, keychain backend label, registered provider count & `has_key` summary (reusing C2/C3 `auth::auth_cli` / `GatewayAuthority` read-only helpers).
     2) **Unified `qioqiod` Daemon & Hosted Sessions**: inspect `qioqio_daemon::default_session_registry_path(...)` (`qioqiod-sessions.json`) and report `running` / `not_running`, `pid`, `mode`, `gateway_control_port`, and hosted session count/IDs (handling missing/malformed snapshot gracefully).
     3) **Local ACP Adapter Readiness**: check presence of configured/common ACP adapter binaries (`claude-agent-acp`, `pi-acp`, `codex`) and whether `persistent_session` is enabled via profile or `QIOQIO_ACP_PERSISTENT_SESSION`.
2. **End-to-End Integration Test (`crates/cli/tests/e2e_doctor_unified.rs`)**:
   - Boot an isolated in-process `qioqiod` (`UnifiedDaemonRuntime` with `session_registry_path` inside a temp `QIOQIO_HOME` and 1 hosted `MockSessionBackend`), register a provider via Gateway or `providers.json`, and run the real `qioqio-harness doctor --json` and `doctor` text binary:
     - Assert JSON parses cleanly, reports `authority == "gateway"`, lists the hosted session ID and `gateway_control_port`, and contains **zero plaintext secrets** in stdout/stderr.
     - Assert clean behavior when no `qioqiod` snapshot exists (`not_running`).

#### Code Anchors & Boundaries
- **In Scope**: `crates/cli/src/interactive/doctor/`, `crates/cli/src/commands/extra.rs` (only `DoctorCliArgs`), `crates/cli/src/main.rs` (only `Some(Commands::Doctor(args))`), `crates/cli/src/auth/auth_cli.rs` (only exposing read-only helper if needed), `crates/cli/tests/e2e_doctor_unified.rs`.
- **Out of Scope**: Do NOT modify `evals/`, `crates/evals/`, `crates/tools/`, `crates/cli/src/ui_core/`, `crates/cli/src/ui_iocraft/`, `crates/cli/tests/headless_ui_core_tests.rs` (owned by B4), `crates/desktop/`, `crates/qioqiod/`, `gateway/`, or root `Cargo.toml`.

#### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo clippy -p qioqio-cli --no-deps --all-targets -- -D warnings
RUSTC_WRAPPER="" cargo test -p qioqio-cli --lib -- doctor
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test e2e_doctor_unified --test e2e_auth_gateway_live --test e2e_delta_modes_swarm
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
