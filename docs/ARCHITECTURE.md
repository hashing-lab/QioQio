# qioqio-harness Architecture

`qioqio-harness` is a unified, RAG-free, hot-pluggable, self-evolving **Agent Harness** built in Rust (Edition 2024, Tokio async runtime). It serves both as an autonomous native execution kernel across software engineering, code/security auditing, pentest/CTF, and multi-agent collaborative proposal tasks, and as a unified orchestrator for heterogeneous external agents (`pi-agent`, `claude-code`, `codex`, `gemini-cli`, `opencode`) over standardized process seams.

---

## 1. Architectural Hard Constraints (R1)

1. **Zero Heavy RAG / Vector DBs**: No Qdrant, pgvector, Neo4j, embedding services, or resident vector indices. Retrieval relies on real-time exact search (`ripgrep` / `ast-grep` wrappers), 3-stage `SKILL.md` progressive disclosure, filesystem state, and lightweight local persistence (`JSONL+Git` and `SQLite WAL`).
2. **Zero `cdylib` Hot-Plug**: Built-in plugins (`M01`–`M13`) are statically compiled `HarnessPlugin` async trait objects dynamically mounted/unmounted by `PluginManager`. External tools and third-party agents attach strictly across process-level seams (`Subprocess`, `ACP`, `MCP stdio`).
3. **Event Sourcing & Context Decoupling**: All inputs, steering injections, model requests/responses, tool calls/results, hook decisions, external agent outputs, blackboard mutations, compaction checkpoints, and verification results append as immutable `EventEnvelope` records into a tree-structured JSONL log (`id`, `parent_id`), enabling `/tree` rollback and branching without mutating history.
4. **KV-Cache Priority Discipline**: `static_system_prefix` is strictly static (never embedding dynamic timestamps), tool parameter schemas are recursively canonicalized in `BTreeMap` key order, and capability changes use `visible_tool_mask` filtering rather than mid-session prefix rewrites.
5. **Bitter Lesson Durability**: Every plugin declares `Durability::{Substrate, Capability, Scaffold { introduced_at, expires_at, rationale }}`. `Scaffold` plugins (`M12`) have explicit 90-day expiration metadata and are cleanly removable via `--disable-scaffolds` for Deletion Tests.
6. **100% Offline Deterministic Verification**: All tests and ablation suites execute offline with zero live network calls or live CTF targets via `MockLlmProvider` (`--mock-script`) and `tests/fixtures/mock_acp_agent.py`.

---

## 2. 10-Crate Zero-Leakage Dependency DAG

Third-party SDK types (`genai`, `agent-client-protocol`, `rmcp`, `rusqlite`, `rightkit-sandbox`, `toml`, `clap`, `tokio-tungstenite`) never leak into `crates/core`:

```
                      ┌─────────────────────────┐
                      │   qioqio-cli (binary)   │
                      │   `qioqio-harness`      │
                      └──────┬───────────┬──────┘
                             │           │
                ┌────────────▼───┐  ┌────▼──────────────┐
                │  qioqio-evals  │  │  qioqio-daemon    │
                └────────────┬───┘  │ (IPC / stdio / WS)│
                             │      └────┬──────────────┘
         ┌─────────┬─────────┴┬──────────┼──────────┬──────────┐
         ▼         ▼          ▼          ▼          ▼          ▼
   qioqio-llm  qioqio-    qioqio-    qioqio-    qioqio-    qioqio-
   (genai)     sandbox    tools      adapters   plugins    profiles
              (rightkit)            (acp/rmcp)  (sqlite)    (toml)
         └─────────┴──────────┴────┬─────┴──────────┴──────────┘
                                   ▼
                      ┌─────────────────────────┐
                      │   qioqio-core (frozen)  │
                      │  pure domain traits &   │
                      │   dual-loop microkernel │
                      └─────────────────────────┘
```

- **`qioqio-core`**: `async-trait`, `chrono`, `serde`, `serde_json`, `thiserror`, `tokio`, `tracing`, `uuid` only.
- **`qioqio-llm`**: Thin wrapper around `genai 0.7.5`, `PrefixStabilityGuard`, `ReasoningSandwichProvider`, `FailoverProviderPool`, `MockLlmProvider`.
- **`qioqio-sandbox`**: `LocalProcessProvider`, `GitWorktreeProvider` (+ serial `WorktreeMergeQueue`), `DockerProvider`, `SnapshotCapable`, plus cross-platform OS confinement (`rightkit-sandbox` Seatbelt / Linux Landlock+seccomp+optional `bwrap` / Windows AppContainer) and `ScopedNetProxy` loopback whitelist proxy (with domain QPS limiter, target circuit breaker, and `X-Harness-Session`).
- **`qioqio-tools`**: 9 built-in tools (`read`, `write`, `hashline_edit`, `apply_patch`, `bash_pty` routed through `qioqio-sandbox` OS confinement, `mux_session`, `spawn_subagent`, `audited_rg`, `ast_grep_wrapper`), read-parallel/write-barrier `ToolScheduler`, `ToolSearchTool`, `CodeModeTool` (all substeps pass through `PluginManager::wrap_tool_call`).
- **`qioqio-adapters`**: `NativeExecutor`, `AcpAgentAdapter` (`agent-client-protocol 5.6.1`), `BlackboardMcpServer` & `McpToolAdapter` (`rmcp 3.12.0`), `GenericCliAdapter`.
- **`qioqio-plugins`**: Hot-pluggable `M01`–`M13` (modularized subdirs `m02_progressive_skills/`, `m04_state_blackboard/`, `m07_deterministic_verifier/`, `m08_clean_critic/`, `m10_safety_guard/`, `m11_multi_agent_orchestrator/`, `m13_output_compressor/`) + `JsonlGitStore` / `SqliteWalStore`.
- **`qioqio-daemon`**: Background session daemon host (`local IPC .sock/Named Pipe`, `--stdio` SSH tunnel, authenticated WebSocket), UTF-8 NDJSON wire framing, `OutboundRedactor`, webhook notifier, and incremental `--from-seq` attach/detach client.
- **`qioqio-profiles`**: 5-layer TOML merge (`CoreDefaults -> User ($QIOQIO_HOME/config.toml) -> Model -> Scenario -> Project/CLI` + `$unset`/`$append` + `UserAuxConfig`) & 4-D `TaskRecommender`.
- **`qioqio-evals`**: Offline ablation & Deletion Test runner (`Pass@1`, `pass^k`, tokens, latency, comparison delta).
- **`qioqio-cli`**: Single-binary CLI (`setup`, `run`, `chat`, `daemon`, `attach`, `recommend`, `replay`, `tree`, `agents`, `bb`, `bb-mcp`, `eval`) and cross-crate runtime bridges (`LiveEngineBackendHook`, `DaemonBridge`, TUI/Plain frontends).

---

## 3. Dual-Loop Engine & 6-Stage Onion Plugin Lifecycle

`HarnessEngine` executes an outer Follow-up loop around an inner autonomous turn loop:
1. **`before_agent`**: Fail-closed initialization, sandbox provisioning (`M06`), credential capture/stripping (`M10`), skill catalog scan (`M02`).
2. **Inner Loop**:
   - Budget guard (`max_steps`, `max_tokens`, `max_wall_secs`) & cancellation check.
   - Drain pending `SteeringMessage`s before model call and between tool execution waves.
   - Automatic L2 compaction when message count exceeds `compaction_message_threshold` (`pre_compact` preserves `pinned_constraints` verbatim).
   - **`before_model`**: Context projection (M02 skill index, M04 Top-k blackboard, M03 deferred `visible_tool_mask`, M09 stage inference).
   - **`wrap_model_call`**: Onion middleware for Reasoning Sandwich effort mapping, failover cooldown pool (`M09`), and parameter defaults.
   - **`after_model`**: Model response inspection/gating (`M12` Reflector).
   - **`wrap_tool_call`**: Read-parallel / write-barrier wave scheduling (`ToolScheduler`), M10 fail-closed scope/secret/HITL guard, M05 L1 spill-to-disk offloading, M07 lightweight post-tool verification.
3. **Outer Loop & `on_stop`**:
   - Pops queued `FollowUpTask`s before stopping.
   - **`on_stop`**: Bounded by `max_stop_retries` (`StopVerdict::{Allow, Retry, RetryLimitExceeded, Block}`), running deterministic command checks (`M07`), clean-context review & citation verification (`M08`), and pre-completion checklist (`M12`).
4. **`after_agent`**: Worktree auto-commit + serial rebase/merge on verified success (`M06`), guaranteed sandbox teardown, and session cleanup.

---

## 4. Event Sourcing & KV-Cache Discipline

- **Tree Event Log (`JsonlTreeEventLog`)**: Each `EventEnvelope` stores `id`, `parent_id`, `timestamp`, `agent_id`, `executor_kind`, and typed `EventPayload`. A sidecar `<log>.head` file atomically tracks the active branch tip (`{"head": "<event_id>"}`).
- **Crash Recovery & Validation**: Trailing truncated JSON lines are recovered safely on open; corrupt middle lines and dangling `parent_id` references fail closed.
- **Prefix Stability**: `hash_static_prefix` computes a 128-bit FNV-1a digest over `static_system_prefix` and all unmasked canonicalized `ToolSpec` definitions. `PrefixStabilityGuard` verifies across turns that prefixes never mutate, while `visible_tool_mask` restricts exposed tools per turn or role.

---

## 5. 3-Layer Sandbox & Unified ACP/MCP Seams

| Layer | Provider | Isolation Mechanism | Safety Guarantees |
|---|---|---|---|
| 1 | `LocalProcessProvider` | `rightkit-sandbox` OS confinement + `ScopedNetProxy` | Seatbelt / Landlock+seccomp+optional `bwrap` / AppContainer + DNS-once proxy & fail-closed |
| 2 | `GitWorktreeProvider` | Dedicated git worktree + `rightkit-sandbox` confinement | Serial mutex `WorktreeMergeQueue` + conflict detection |
| 3 | `DockerProvider` | Containerized execution (`--cap-drop=ALL`, `--read-only`) | Strictly forbids host `docker.sock` exposure |

External agents attach via `AcpAgentAdapter` (`ACP v1` stdio NDJSON-RPC) with automatic `mcpServers` injection pointing to `qioqio-harness bb-mcp --blackboard <path>` plus `QIOQIO_BLACKBOARD_PATH`, `QIOQIO_SESSION_ID`, `QIOQIO_AGENT_ID`, and `QIOQIO_HARNESS_BIN`. `GenericCliAdapter` provides subprocess fallback for non-ACP tools.

---

## 6. Plugin Inventory & Bitter Lesson Durability

| ID | Plugin | Durability | Responsibility |
|---|---|---|---|
| `m01_exact_search` | `ExactSearchPlugin` | `Substrate` | Audited `rg` (exit 1 vs 2, `files_with_matches`) & `ast-grep` |
| `m02_progressive_skills` | `ProgressiveSkillsPlugin` | `Substrate` | `SKILL.md` 3-stage disclosure & `AGENTS.md` map |
| `m03_deferred_tools` | `DeferredToolsPlugin` | `Substrate` | `tool_search` mask reveal & `code_mode_batch` |
| `m04_state_blackboard` | `StateBlackboardPlugin` | `Substrate` | Core/Working/Archive projection, `JsonlGit` / `SqliteWal`, intent locks |
| `m05_context_hygiene` | `ContextHygienePlugin` | `Capability` | L1 output spill, L2 policy-pinned compaction, L3 `/tree` reset |
| `m06_sandbox_isolation` | `SandboxIsolationPlugin` | `Substrate` | Fail-closed sandbox lifecycle & serial merge queue |
| `m07_deterministic_verifier` | `DeterministicVerifierPlugin` | `Substrate` | PostToolUse & bounded `on_stop` command verification |
| `m08_clean_critic` | `CleanCriticPlugin` | `Capability` | Clean-context rubric grader, author anonymizer, `CitationVerifier` |
| `m09_model_router` | `ModelRouterPlugin` | `Substrate` | Stage routing, Reasoning Sandwich, exponential cooldown pool |
| `m10_safety_guard` | `SafetyGuardPlugin` | `Substrate` | Modular `m10_safety_guard/` (`path_guard`, `hitl`, `redaction`), `.aiignore` enforcement, test-tamper lock, budget breaker |
| `m11_multi_agent_orchestrator` | `MultiAgentOrchestratorPlugin` | `Capability` | Single / OrchestratorWorker / BlackboardSwarm / `<=2` GroupDebate, `spawn_subagent`, task rosters |
| `m12_temporary_scaffolds` | `TemporaryScaffoldsPlugin` | `Scaffold` | LoopDetection, Reflector, PreCompletionChecklist (90d expiry) |
| `m13_output_compressor` | `OutputCompressorPlugin` | `Capability` | Structured output dehydrator, SHA-256 fingerprint dedup, Terse Worker Mode, `[Clock]` slot budget bar |
| `m18_pyrit_redteam` | `PyritRedteamPlugin` | `Capability` | Strictly opt-in PyRIT red-team toolset (4 deferred `pyrit_*` tools), refusal detection (`heuristic\|llm_scorer\|hybrid`), high-risk AskUserCard auto-jailbreak confirmation, M10 egress/HITL guard for external targets, cross-provider `attacker_model`, live `pyrit_progress` notices |

---

## 7. 5-Layer Profiles, 4-D Recommender & Deletion Test

- **5-Layer Merge**: `Core Defaults -> User ($QIOQIO_HOME/config.toml) -> Model (profiles/models/*.toml) -> Scenario (profiles/scenarios/*.toml) -> Project (.qioqio/*.toml) / CLI Overlay / --set / --unset`. Supports `"$unset"` / `"$append"` at every table depth, pre-extracted `UserAuxConfig`, and strict `#[serde(deny_unknown_fields)]` validation.
- **4-D Recommender (`recommend`)**: Scores `verifiability`, `breadth_parallelism`, `write_coupling`, and `side_effect_risk` via deterministic rules or low-cost classifier LLM mode.
- **Ablation (`eval`)**: Runs isolated per-repeat trials in fresh temp workspaces, computes `Pass@1`, `pass^k`, `total_tokens`, and `latency_ms`, and under `--disable-scaffolds` / `--compare-deletion` compares baseline vs scaffold-free runs.

---

## 8. Session Ownership, Context Compaction & Known Limitations

### Core Architecture Discipline (Locked)
1. **Single Authoritative Session Owner & Canonical Session Paths**: Only the owning runtime (`qioqio-harness` / `qioqio-daemon` + `HarnessEngine::compact_messages_with_request_id`) owns active LLM context mutations. `canonical_event_log_path` resolves directory symlinks, file symlinks, and dangling file symlinks so `events.jsonl`, `.head`, and `.lock` always share one authoritative canonical path. All mutating writers (`run`, `chat`, `daemon`, `compact`, `tree --rollback`, Desktop rollback) acquire a canonical, persistent OS file lock (`SessionWriteLock` at `<canonical_events.jsonl>.lock`, never unlinked on drop) *before* opening/restoring `events.jsonl` and hold it until *after* `.head` commits atomically. When a live Daemon owns a session over local IPC, standalone `qioqio-harness compact` routes through `ClientFrame::Compact` instead of bypassing the Daemon, while standalone `run`/`chat`/`tree --rollback` fail closed on ownership conflict.
2. **History vs. Active Context vs. Timeline Projection**:
   - *Conversation History*: `JsonlTreeEventLog` (`events.jsonl`) and stored user/assistant timeline records remain append-only and intact.
   - *Active Context*: Brand-new writable sessions immediately persist an empty `.head` (`{"head": null}`) before any first append so a crash/SIGKILL before the first `.head` commit never promotes an uncommitted event. Native L2 compaction appends a `CompactionCheckpoint` (`pruned_up_to`, `summary`, `kept_messages`, optional `request_id` for idempotent retry) and advances `.head` atomically via temp-file rename + parent-dir fsync; in-memory `head` advances only after `.head` rename succeeds, and reopen fails closed on corrupt/dangling `.head` or ambiguous multi-root/branched headless logs (while still recovering valid legacy linear headless logs).
   - *Timeline Projection*: UI renders an independent `TimelineItem::ContextCompaction` summary card keyed by full `checkpoint_event_id` (`compact-{full_id}`, idempotent across Daemon replays/retries), persists thread + timeline updates and `pending_compaction_request_id` in a single SQLite transaction (`commit_thread_and_timeline`), stages initial external Daemon attach sync (`Welcome` + catch-up `EventDelta`s until `InitialSyncComplete`) for atomic cold-start persistence, and reconciles read-only against `<session_dir>/events.jsonl` active lineage on reopen (`bootstrap`), `select_thread`, `TurnComplete`, `Connected`, and rollback.
3. **Lifecycle Serialization & Fail-Safe Persistence**: Running/streaming turns reject concurrent compaction (`write_lock` / `SessionStatus::is_active_work()`), Desktop retains `pending_compaction_request_id` across unknown/unconfirmed outcomes for idempotent retry/reopen reconciliation while clearing it on definitive pre-commit rejection, queues new turns submitted while `compaction_in_flight` is active, and rolls back uncommitted Desktop UI mutations on DB persistence errors without allowing standalone `StatusUpdate`/`Welcome` frames to bypass missing compaction cards.
4. **Truthful Context Accounting & Live Sync**: Separate latest single-request `last_input_tokens`, cumulative latest-turn `last_turn_input_tokens`, owner `active_context_tokens_est`, and `known_model_context_limit` — reporting `Unknown` (`None`) when capacity or telemetry is unavailable. `DaemonSessionHost` broadcasts `ServerFrame::StatusUpdate` on turn status transitions and compaction so attached Desktop clients stay synced live without historical replay rewinding newer owner metrics. Schema v6 migration adds `pending_compaction_request_id` and clears unverified legacy placeholder usage/windows (`4_200`/`200_000` on unlisted models) while preserving verified catalog windows, reported custom windows, real telemetry, and byte-identical `timeline_items`.
5. **Session-Scoped Capability Discovery**: Compaction availability is resolved from actual session owner capabilities and lifecycle state as `Supported | Unsupported | ProbeFailed | Unknown` (never conflating ACP probe failures with confirmed `Unsupported`).
6. **Locked Workspace Quality Gates & Soft LOC Governance**: CI enforces `--locked` compilation, `-D warnings` workspace clippy, full Linux lib+integration test coverage across all baseline crates (split between Desktop `aws-lc-rs` and Gateway `ring` invocations to avoid `rustls` feature-unification conflicts), soft tiered LOC review (`scripts/audit_code_size.py`: 500/800/1000/1500/2000 tiers without hard artificial ceilings), bounded error-prioritized Toast stacks (`MAX_VISIBLE_TOASTS = 2`), shared UI controls (`controls.rs` / `ControlMetrics`), and constant-derived UI copy.

### Current Support Boundaries & Tracked Follow-Up
- **Native Runtime (`qioqio-harness` & `qioqio-daemon`)**: Supports authoritative L2 compaction via `qioqio-harness compact [--request-id <id>]`, `/compact` over `ClientFrame::Compact`, and `qioqio-desktop` async subprocess/IPC wiring when persisted `events.jsonl` exists and no turn is running.
- **External ACP / CLI Agents**: Advertise `Unknown` prior to capability discovery, `ProbeFailed` when probing fails, and `Unsupported` once discovered without a compaction command; Desktop never synthesizes fake client-side compaction for ACP backends.
- **Legacy Pre-`a085b06` Event Logs**: Historical logs created before `a085b06` stored formatted `[Conversation History]...[Current Request]` wrappers directly inside `UserInput.content`. On resume, `qioqio-harness` preserves original `UserInput` records verbatim rather than heuristically stripping user text; new Native turns written since `a085b06` store clean per-turn `UserInput` payloads and reconstruct conversation history from structured lineage.
- **Tracked Open Independent Technical Debt (Deferred Outside This Governance Cycle)**:
  - Durable Unified Daemon (`qioqiod`) restart recovery for long-running interactive sessions across `qioqiod` process restarts
  - Gateway SSE Cancel baseline failure
  - `rustls` feature / test fixture `CryptoProvider` initialization when combining Desktop + Gateway crates in a single `--workspace` test binary
  - `crates/cli/tests/e2e_v060_integration.rs` (pre-existing baseline suite failure)
  - Legacy pre-`a085b06` embedded-history `UserInput` records (preserved verbatim on resume)
  - Gateway / Daemon large-file modularization governance

## 9. Reasoning Governance Architecture (Strong-Reasoning Models)

To prevent runaway pure-reasoning chains without sacrificing KV-cache prefix hits (`PrefixStabilityGuard` epoch 0), `crates/core/` immutability, or domain-agnostic Rust invariants, reasoning governance is layered cleanly across `qioqio-llm`, `qioqio-plugins`, and `qioqio-profiles` (all new mechanisms default **OFF** per D9 and opt in declaratively via `[[model.model_overrides]]` or scenario profiles):

1. **Explicit Guard Tier Decoupling (`crates/llm/src/reasoning_guard_obs.rs`, `reasoning_guard.rs`)**: Callers scope `ACTIVE_GUARD_TIER` (`Probe | Focus | WrapUp | Synthesizer`) via `scope_reasoning_guard_tier(...)` (falling back to legacy request classification only when absent). `ReasoningPhaseGuardProvider` enforces tier-specific pure-reasoning limits and emits structured `tracing` `reasoning_observation` events (`tier`, `chars`, `est_tokens`, `cjk_ratio`, `secs`, `tps`, `ended_by`, `spin{s1,s2,s4}`, `effort_wire`, `cache_read_tokens`) without mutating `events.jsonl`.
2. **Scoped Effort Floor & Capability-Degrading Thinking Budgets (`crates/llm/src/genai_adapter/`)**: `MinEffortFloorScope::ToolTurns` protects tool-bearing turns against malformed tool calls while keeping tool-less WrapUp turns unclamped. Optional per-role `thinking_budget_tokens` degrades automatically via a per-provider `AtomicBool` capability latch if an upstream gateway rejects `thinking.budget_tokens`.
3. **Per-Role Effort Policy & Hysteresis (`m11_multi_agent_orchestrator/effort_policy.rs`)**: `WorkerEffortController` assigns decoupled `probe / focus / wrapup / synthesizer` efforts, applies one-shot Focus stagnation escalation with `escalation_min_hold_turns` hysteresis (avoiding KV-cache message-prefix thrashing), self-heals unregistered tool names with bounded +1-effort retries + `visible_tools` ephemeral tail + sticky hold, and enforces single-recovery precedence (`scope_suppress_reasoning_salvage` prevents double-salvage).
4. **Dual-Watermark Soft Pacing & Campaign EMA (`m11_multi_agent_orchestrator/{reasoning_pacing,pacing_copy}.rs`)**: `ReasoningPacingTracker` consumes `ReasoningCallHook` observations into levels `L0` (inline `think_last=X/budget=Y` on `[Slice Budget]`), `Cold` (`step==0` opening anchor coalesced into one tail block), `L1` (soft watermark numeric nudge with hysteresis clear), and `L2`/`L3` (post-salvage discipline). A campaign-scoped `CampaignPacingBoard` maintains `(model, tier)` EMA across cold workers while ignoring `Synthesizer`, `WrapUp`, errors, and gateway-degraded windows (`tps < 50%` baseline).
5. **Inverted-Pyramid Cold Slices (`m11_multi_agent_orchestrator/slice_layout.rs`)**: Structures `<frontier_probe_slice>` top-to-bottom as `focus:` (exempt) -> `reference (consult on demand — do NOT summarize or restate):` (optional `mission_context.md` spill + top-N expanded evidence + compact pointers) -> `action_contract:` (exempt, domain-agnostic).
6. **Content-Level Spin Detector (`crates/llm/src/reasoning_spin.rs`)**: Streaming fixed-memory `S1` context-echo, `S2` symbolic/numeric density (requiring digits/`0x` to avoid prose false positives), and `S4` 4-gram novelty checks run strictly during `PureReasoning` (immune once `TextDelta`/`ToolCallDelta` begins) in `Off | Shadow | Enforce` modes, defaulting to `Shadow` for precision calibration before enforcement.

---

## 10. Desktop and Gateway Implementation Map

The public entry points stay stable. Add code beside the responsibility it extends rather than growing a facade.

| Area | Implementation |
| --- | --- |
| Desktop window | `crates/desktop/src/ui/shell/` separates the frame, input wiring, window actions, dock and overlays. |
| Composer and handoff | `crates/desktop/src/state/app_state/composer_and_handoff/` separates drafts, model routing, submission, handoff, compaction and runtime updates. |
| Desktop HTTP | `crates/desktop/src/infra/http_client/` separates gateway data, provider operations and protocol-specific probes. |
| Desktop SQLite | `crates/desktop/src/infra/db/` separates ordered migrations, atomic workspace persistence and planning records. |
| Gateway contract | `gateway/crates/qioqio-contract/src/api/` groups wire types by domain; callers still import them through `qioqio_contract::api`. |

Run `python3 scripts/audit_code_size.py` before adding to an oversized module. The report is advisory; choose boundaries that can be named by responsibility and tested independently.
