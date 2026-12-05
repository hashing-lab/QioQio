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
| `B4` | Codex | `d099f74` | `6d0b694` | `evals/v08_regression_suite.json` + `ExpectedTrajectoryEvent` lineage assertions (`Pass@1 = 1.0`) + TUI `ClearStreamingPreview` & post-cancel late-delta suppression |
| `A0/A1/A2/D1/D2/D3` | Antigravity | `090d127`..`0a777be` | direct on integration branch | Rollback anchors, 20-crate unified monorepo, `MultiSessionManager` + `qioqiod` + atomic `HostedSessionsSnapshot`, real ACP M07 retry + self-hosted bugfix, GPUI Desktop live `qioqiod` + Gateway Providers/Usage/Rules/Shared Approvals + Sidebar live session auto-discovery |

---

## Batch 4 — Final Pre-RC Task Card (B4 Merged; C4 In Flight)

- **Task Card B4 (Codex)**: **MERGED & VERIFIED** (`d099f74` merged via `6d0b694`). M3 core offline engineering deliverables are complete; no further Codex parallel card is needed for v0.8 RC.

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

- **Task ID**: `D2` / `D3` — **DONE & VERIFIED** (`ae3dba1`, `0a777be`)

---

## Queued Future Milestone Note — M4 Unified Desktop Product Design & Tauri Removal Gate

> **Status**: Recorded for future M4 phase only (2026-12-05). **Does NOT change current R&D priority and does NOT trigger any standalone UI refactoring task right now.**

1. **Design-First Gate Before Formal M4 UI Work**: Define QioQio's overall visual direction, information architecture (IA), lightweight Design System, and shared GPUI component specification before expanding formal M4 Desktop UI views.
2. **Unified Migration & Polish Process**: Treat Tauri Dashboard migration, GPUI live data wiring, and overall UI visual refinement as a single unified product design workflow to avoid "migrate first, redo later" churn.
3. **Full Tauri Dependency Removal in M4**: Remove all Tauri dependencies and retire `gateway/app/src-tauri` cleanly within M4 (after feature parity and required platform verification) so Tauri is never carried into subsequent milestones.
