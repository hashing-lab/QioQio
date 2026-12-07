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
| `C4` | ZCode | `8c43a5b` | `1a49b02` | Unified `qioqio-harness doctor [--json]` covering credential authority, live `qioqiod` hosted sessions snapshot, and local ACP adapter readiness (`e2e_doctor_unified` 3/3, `doctor` lib 12/12) |
| `A0/A1/A2/D1/D2/D3` | Antigravity | `090d127`..`0a777be` | direct on integration branch | Rollback anchors, 20-crate unified monorepo, `MultiSessionManager` + `qioqiod` + atomic `HostedSessionsSnapshot`, real ACP M07 retry + self-hosted bugfix, GPUI Desktop live `qioqiod` + Gateway Providers/Usage/Rules/Shared Approvals + Sidebar live session auto-discovery |

---

## Batch 4 — Final Pre-RC Tasks (ALL MERGED & VERIFIED)

- **Task Card B4 (Codex)**: **MERGED & VERIFIED** (`d099f74` merged via `6d0b694`).
- **Task Card C4 (ZCode)**: **MERGED & VERIFIED** (`8c43a5b` merged via `1a49b02`).
- **v0.8 RC Status**: All planned v0.8 parallel task cards (`B1`–`B4`, `C1`–`C4`, `D1`–`D3`, `A0`–`A2`) are integrated on `qioqio_v08_unified_architecture`. See `docs/v0.8/RELEASE_CHECKLIST.md` for verified evidence and remaining target-environment checks (macOS GUI/Keychain/proxy & online streaming smoke).

---

### Task Card D2 — Antigravity (Mainline): Unified `qioqiod` Control Surface & GPUI Desktop Dashboard Parity (Usage/Monitor + Session Picker) (M2 / M4)

- **Task ID**: `D2` / `D3` — **DONE & VERIFIED** (`ae3dba1`, `0a777be`)

---

## Engineering Governance, UI Polish & Session Persistence Hardening — CLOSED & INTEGRATED (2026-12-07)

- **Branch / Approved HEAD**: `code_quality_and_ui_polish` @ `94ca107af0c8d1e8d965314196bcb1dc64fad526` (includes `qioqio_v08_unified_architecture` @ `810d676` via `773f880`)
- **Integration Target / Merge Commit**: `main` @ `2c21ab3d7447e3c3033830f347516eb459183e54` (`--no-ff`, 0 conflicts)
- **Status**: **DONE & CLOSED** — Final Persistence Acceptance passed (`APPROVE`); post-merge workspace check, `-D warnings` clippy, session persistence regressions (real `qioqio-harness` binary), Desktop UI automation, and live Wayland GPUI Desktop launch all passed.
- **Next Priority**: **Resume M5 R&D Plan** (no further broad governance review or refactor loop).
- **Retained Open Follow-Up Technical Debt (NOT resolved in this merge)**:
  1. Unified Daemon restart recovery
  2. Gateway SSE Cancel
  3. Rustls Feature / Fixture
  4. `e2e_v060_integration`
  5. Legacy embedded-history `UserInput`
  6. Gateway / Daemon large-file governance

---

## Queued Future Milestone Note — M4 Unified Desktop Product Design & Tauri Removal Gate

> **Status**: Recorded for future M4 phase only (2026-12-05). **Does NOT change current R&D priority and does NOT trigger any standalone UI refactoring task right now.**

1. **Design-First Gate Before Formal M4 UI Work**: Define QioQio's overall visual direction, information architecture (IA), lightweight Design System, and shared GPUI component specification before expanding formal M4 Desktop UI views.
2. **Unified Migration & Polish Process**: Treat Tauri Dashboard migration, GPUI live data wiring, and overall UI visual refinement as a single unified product design workflow to avoid "migrate first, redo later" churn.
3. **Full Tauri Dependency Removal in M4**: Remove all Tauri dependencies and retire `gateway/app/src-tauri` cleanly within M4 (after feature parity and required platform verification) so Tauri is never carried into subsequent milestones.
