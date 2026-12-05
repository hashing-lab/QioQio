# QioQio v0.8 — Parallel Task Cards (Batch 1)

All write tasks MUST run in an isolated git worktree/branch branched from the recorded base SHA. Maintainer (Antigravity) owns serial integration, contract alignment, and post-merge re-verification.

---

## Task Card B1 — Codex (Recommended): Native Streaming Pipeline & Provider Stream Integrity

- **Task ID**: `B1` — **MERGED & VERIFIED** (`2e5f4d2` merged via `1328803` on `qioqio_v08_unified_architecture`)
- **Owner**: Codex (implemented) / Antigravity (reviewed, merged, post-merge re-verified)

---

## Task Card B2 — Codex (Recommended): Multi-Endpoint Failover, Token-Budget Compaction & CLI Composer CJK/Grapheme UX

- **Task ID**: `B2`
- **Owner**: Codex (independent implementation; Antigravity integrates & verifies)
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after B1 integration)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-b2-native-quality`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §4 & `05-ROADMAP.md` M3

### Objective & Acceptance Criteria
1. **Fix Same-Endpoint Failover (`crates/cli/src/wiring/llm.rs:221-226`)**: Allow `fallback_models` that specify a distinct provider/endpoint (e.g., `provider/model` or configured failover provider profile) to build distinct `LlmProvider` targets instead of cloning the exact same `primary` endpoint, while preserving existing same-provider model override behavior when no distinct provider is specified.
2. **Token-Budget Compaction & Smarter Token Estimation (`crates/llm/src/output_ceiling/math.rs`, `crates/core/src/engine.rs`)**:
   - Improve token estimation beyond naive ASCII `chars / 4` (account accurately for CJK/multibyte UTF-8 & JSON tool payloads so long Chinese/code sessions do not silently overflow).
   - Support an additive `compaction_token_threshold: Option<u64>` alongside existing `compaction_message_threshold` in `EngineConfig` so compaction triggers before hitting context limits even with few large messages.
3. **CLI `ComposerCore` Grapheme / CJK Editing Hardening (`crates/cli/src/ui_core/composer_core*.rs`)**:
   - Verify and fix cursor movement (`Left`/`Right`/word jump/backspace/delete) across CJK wide characters, multi-codepoint emoji/combining clusters, and multi-line wrapping without byte-index panics or cursor drift; add deterministic unit tests.

### Code Anchors & Boundaries
- **In Scope**: `crates/llm/src/output_ceiling/`, `crates/core/src/engine.rs` (additive `EngineConfig` field with `Default` preserved), `crates/cli/src/wiring/llm.rs`, `crates/cli/src/ui_core/composer_core*.rs`, and corresponding tests.
- **Out of Scope**: Do NOT modify `gateway/`, `crates/desktop/`, `crates/qioqiod/`, `crates/adapters/`, `crates/plugins/src/m11_*`, or root `Cargo.toml` workspace membership.

### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo clippy -p qioqio-core -p qioqio-llm --no-deps --all-targets -- -D warnings
RUSTC_WRAPPER="" cargo test -p qioqio-core -p qioqio-llm
RUSTC_WRAPPER="" cargo test -p qioqio-cli --lib composer_core
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test e2e_delta_modes_swarm --test headless_ui_core_tests
```
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after A1 unified workspace commits)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-b1-native-streaming`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §4

### Objective & Acceptance Criteria
1. Wire true token-by-token native streaming end-to-end from `LlmProvider::stream()` through `HarnessEngine::run_agent_loop()` to `UiController` (`UiEvent::StreamingDelta`), removing the `complete()` bottleneck documented at `crates/core/src/engine.rs:616-622` and `crates/cli/src/ui_core/protocol.rs:341-346`.
2. Fix `crates/llm/src/policy_filter.rs` (`ContentPolicyFilterProvider`) to override `LlmProvider::stream()` (it currently falls back to `LlmProvider::stream()` default -> `complete()`, which silently breaks streaming in production via `crates/cli/src/wiring/llm.rs:262`).
3. Verify `FailoverProviderPool::stream()` and `PrefixStabilityGuard::stream()` preserve prefix/cache discipline and never concatenate partial deltas across retries.
4. Acceptance gates:
   - Incremental `TextDelta` and `ReasoningDelta` arrive at `UiEvent::StreamingDelta` **before** model completion.
   - `ToolCallDelta` does not trigger execution of incomplete tool arguments; tools execute only from the finalized `LlmResponse`.
   - Final `EventPayload::ModelResponse` is persisted **exactly once** and matches `replay` / `tree`.
   - Mid-stream cancellation (`CancellationToken`) aborts cleanly with no fake completed `ModelResponse`.
   - All existing hooks (`before_model`, `wrap_model_call`, `after_model`, `m10_safety_guard`, `m07_deterministic_verifier`) continue to run.
   - If time permits after streaming is green, inspect `crates/cli/src/wiring/llm.rs:221-226` (same-endpoint failover fallback) and record or fix separately.

### Code Anchors & Boundaries
- **In Scope**:
  - `crates/core/src/{engine.rs,executor.rs,model.rs}` (keep `qioqio-core` dependency-free and backward-compatible; additive optional stream callback/channel only)
  - `crates/llm/src/{policy_filter.rs,failover.rs,prefix_guard.rs,mock.rs}`
  - `crates/cli/src/interactive/{controller*.rs,turn_exec.rs}`
  - `crates/cli/src/ui_core/{controller*.rs,protocol.rs}`
  - Unit & integration tests in `crates/core`, `crates/llm`, `crates/cli`
- **Out of Scope**:
  - Do NOT modify `gateway/`, `crates/desktop/`, `crates/qioqiod/`, or root `Cargo.toml` workspace membership.
  - Do NOT invent a second parallel event log or bypass `PluginManager::dispatch_model_call`.

### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo test -p qioqio-core -p qioqio-llm
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test e2e_delta_modes_swarm
```

### Delivery Report Format
Return: commit SHA(s), diff summary, exact test commands + exit codes + counts, any real-model test notes/limitations, and rollback note.

---

## Task Card C1 — ZCode (Recommended): Real ACP Interoperability & Bootstrap Readiness

- **Task ID**: `C1` — **MERGED & VERIFIED** (`21ec892` + `3597251` merged via `3227e7c` on `qioqio_v08_unified_architecture`)
- **Owner**: ZCode (implemented & real-verified) / Antigravity (reviewed, merged, resolved ACP usage replay dedup, post-merge re-verified)

---

## Task Card C2 — ZCode (Recommended): Unified Provider/Credential Read Authority (M2 / M5)

- **Task ID**: `C2`
- **Owner**: ZCode (independent design & implementation; Antigravity integrates & verifies)
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after C1 integration & dedup commit)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-c2-unified-resources`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §2 (Data Ownership — D12)

### Objective & Acceptance Criteria
1. **Unify Provider & Credential Discovery Without Dual Writable Authorities**:
   - Inspect Harness auth (`crates/cli/src/auth/{mod.rs,store.rs,scanner.rs}`) vs Gateway provider/keychain (`gateway/crates/qioqio-policy/src/providers.rs`, `gateway/crates/qioqio-platform/src/keychain.rs`, `gateway/crates/qioqio-daemon/src/providers.rs`).
   - Implement a read-through adapter in `crates/cli/src/auth/` (or a thin shared reader using `qioqio-contract` + `qioqio-platform::keychain`) so Harness can resolve Provider metadata (`base_url`, `protocol`, `models`) and API keys stored by Gateway (`KeychainKeyStore` / `providers.json`), while preserving fallback compatibility with legacy `$QIOQIO_HOME/credentials.toml` (migration-safe, zero breaking change for existing CLI users).
2. **Prevent Secret Leakage & Cross-Scanner Divergence**:
   - Ensure resolved secrets are NEVER logged, persisted into `events.jsonl`, or leaked into error strings.
   - Add an explicit one-way import/migration helper (with dry-run preview and rollback safety) to import legacy `credentials.toml` entries into Gateway `ProviderRegistry` + `KeychainBackend` (using in-memory `FakeKeychain` in unit tests so real OS Keychain is never touched by CI).
3. **ACP Persistent Opt-In Profile Wiring**:
   - Wire `persistent_session` cleanly into `RoleBinding` / `AcpTemplate` schema (`crates/profiles/`) and `crates/cli/src/wiring/acp_exec.rs` (complementing C1's `QIOQIO_ACP_PERSISTENT_SESSION` env toggle) with unit tests.

### Code Anchors & Boundaries
- **In Scope**: `crates/cli/src/auth/`, `crates/cli/src/wiring/acp_exec.rs`, `crates/profiles/src/schema/`, and unit/integration tests (may add read-only deps on `qioqio-contract` / `qioqio-platform` / `qioqio-policy` in `crates/cli/Cargo.toml`).
- **Out of Scope**: Do NOT modify `crates/core/src/engine.rs`, `crates/llm/src/output_ceiling/`, `crates/cli/src/ui_core/composer_core*.rs` (owned by B2), `crates/desktop/`, `crates/qioqiod/`, or `gateway/` business logic.

### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo test -p qioqio-profiles -p qioqio-adapters
RUSTC_WRAPPER="" cargo test -p qioqio-cli --lib auth
RUSTC_WRAPPER="" cargo test -p qioqio-cli --test e2e_delta_modes_swarm
```
- **Base Branch / SHA**: `qioqio_v08_unified_architecture` (after A1 unified workspace commits)
- **Isolated Worktree / Branch**: create `worktree` on branch `feat/v08-c1-real-acp-bootstrap`
- **Shared Contract**: `docs/v0.8/CONTRACTS.md` §5

### Objective & Acceptance Criteria
1. Audit and harden real ACP delegation using the existing `crates/adapters/src/acp/` + `crates/cli/src/wiring/acp_exec.rs` + `m11_multi_agent_orchestrator` stack against real locally installed adapters:
   - `claude-agent-acp` (`/home/hunter/.nvm/versions/node/v24.22.2/bin/claude-agent-acp`)
   - `pi-acp` (`/home/hunter/.nvm/versions/node/v24.22.2/bin/pi-acp`)
   - `codex` (`codex app-server` / `codex exec`)
2. Inspect `backup/h-wip-stash-7ab761f` (specifically `crates/adapters/src/acp/persistent.rs` and `crates/adapters/src/codex_app_server.rs` in commit `c39c2589` / `7ab761f`) and selectively port only clean, tested persistent-session / capability-negotiation / cancellation / subprocess-cleanup improvements (using `acpx` purely as an engineering checklist for single-owner queuing, cancel races, and zombie cleanup — NEVER as a runtime dependency).
3. Add an offline regression test in `crates/adapters` / `evals` covering the 3-stage delegation loop (`delegate -> fail -> retry -> pass`) using `tests/fixtures/mock_acp_agent.py`.
4. **Real Delegation Verification (USER AUTHORIZED 2026-12-05 — MUST USE CHEAPEST MODEL)**:
   - User explicitly approved real model usage for C1 & A2 with the **cheapest available model** (e.g., `claude-haiku-4-5` / `haiku` for `claude-agent-acp`, cheapest model for `pi-acp` / `codex`).
   - Run a real delegated task in an isolated temporary git clone (e.g. a small code fix + `cargo test`) via at least one real authorized ACP adapter (`claude-agent-acp` and/or `pi-acp`), verifying: session creation, multi-turn follow-up, permission policy enforcement, cancellation/subprocess cleanup, real git diff inspection, build/test verification, and failure-retry recovery.
   - Honestly mark any adapter lacking auth/quota as `BLOCKED (auth/quota)` — never claim untested compatibility.

### Code Anchors & Boundaries
- **In Scope**:
  - `crates/adapters/src/{acp/*,codex_app_server.rs,lib.rs}`
  - `crates/plugins/src/m11_multi_agent_orchestrator/`
  - `crates/tools/src/subagent.rs`
  - `crates/cli/src/wiring/{acp_exec.rs,acp_guard.rs}`
  - `profiles/` (ACP adapter templates if needed) & `tests/fixtures/`
- **Out of Scope**:
  - Do NOT touch `crates/core/src/engine.rs` (owned by B1), `gateway/`, `crates/desktop/`, or root `Cargo.toml` workspace membership.
  - Do NOT rewrite `AcpAgentAdapter` from scratch or add `acpx` as a dependency.

### Required Verification Commands
```bash
RUSTC_WRAPPER="" cargo check --workspace --all-targets
RUSTC_WRAPPER="" cargo test -p qioqio-adapters -p qioqio-tools
python3 -m unittest discover -s tests/fixtures -p 'test_*.py' -v
```

### Delivery Report Format
Return: commit SHA(s), inspected adapter versions/capabilities matrix, sanitized real-session transcript/diff/test evidence (or explicit `BLOCKED` reason per adapter), offline test results, and risks.

---

## Task Card D1 — Queued (After A1 + B1): GPUI Desktop Minimal Real Wiring

- **Task ID**: `D1`
- **Dependencies**: A1 (`qioqiod` + `MultiSessionManager`) & B1 (Native Streaming events)
- **Scope**:
  1. Add `qioqio-daemon` & `qioqio-contract` dependencies to `crates/desktop/Cargo.toml`.
  2. Replace `spawn_mock_turn_stream` (`crates/desktop/src/state/mock_engine.rs`) with real `qioqio_daemon::attach_session` / `DaemonClient` streaming (`EventDelta`, `PendingHitl`, cancel/approve/deny).
  3. Replace `AgentHttpClient` mock probes (`crates/desktop/src/infra/http_client.rs`) with real authenticated calls to `qioqiod` Gateway Control API (`127.0.0.1:18082`) for Provider CRUD + health/usage.
  4. Keep mock mode behind an explicit dev/offline flag for unit tests; never treat `DesktopDb` as runtime session authority.

---

## Task Card A2 — Queued (After C1): First Real Self-Hosting Bootstrap Run

- **Task ID**: `A2`
- **Owner**: Antigravity (using Stable `qioqio-harness` binary in isolated Candidate worktree)
- **Dependencies**: C1 minimal real ACP pass
- **Scope**: Launch Stable `qioqio-harness` against an isolated Candidate worktree to complete a real small v0.8 bugfix/feature via real ACP delegation -> diff audit -> `cargo test` -> failure retry if needed -> promote only after independent verification. Record success rate, manual interventions, token/cost, and regressions honestly.
