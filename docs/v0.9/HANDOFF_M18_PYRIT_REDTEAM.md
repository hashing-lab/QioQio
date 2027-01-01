# Handoff: `M18` (`m18_pyrit_redteam`) — `pyrit-rs` Integration WIP

- **Date**: 2026-12-29
- **Repository**: `/data/git/qioqio-harness`
- **Branch / Base**: `main` (1 commit ahead of `origin/main`, HEAD `beba5819`)
- **Working Tree State**: **Uncommitted WIP** — 25 modified tracked files + 8 new untracked files (0 staged).
- **Upstream Dependency Pinned**:
  ```toml
  pyrit = { git = "ssh://git@github.com/hashing-lab/pyrit-rs.git", rev = "5c646b4e75f28d5493c8a9f86e2099b73ed5255f", default-features = false, features = ["harness", "sqlite-rusqlite"] }
  ```

---

## 0. Session Update — 2026-12-29 (P0 + P1 Complete)

**P0 status (all done):**
1. ✅ `redteam_cmd.rs` compile errors fixed (dedicated `CliOverrides { model, provider }` fields).
2. ✅ Full gate re-run: `cargo check/clippy --workspace --all-targets --locked` clean (fixed 2 clippy lints: `manual_find` in `refusal.rs`, `collapsible_if` in `redteam_cmd.rs`); targeted suites pass (see §4a).
3. ✅ Stale `M01-M17` copy updated to `M01-M18` in all 5 locations (+ palette alias `m17`→`m18`).
4. ⚠️ **OPEN (user decision)**: CI auth for the private `pyrit-rs` git dependency (deploy key / `insteadOf` rewrite) must be configured before pushing `origin/main`.
   - The e2e test also migrated off the `tempfile` crate to the repo's pure-`std` `TestDir` helper convention (`crates/cli/tests/e2e_pyrit_redteam.rs`).

**P1 status (all done):**
5. ✅ **M10 egress/HITL guard for external PyRIT targets**: `PyritRuntimeHandle` carries an injected `WebEgressPolicy` (derived from `build_web_tools_config(profile)` — i.e. `safety.network_mode` / `allowed_domains` / `allowed_cidrs`); `pyrit_auto_jailbreak` validates `target_endpoint` / `raw_http_request` Host via `validate_url_and_resolve` (fail-closed, `egress policy blocked` prefix) **before** PyRIT dispatches traffic; M10 `wrap_tool_call` extends its `web_egress_retry` escalation to `pyrit_auto_jailbreak` (High-Risk approval card → one-shot `with_approved_egress_url` retry). Standalone `redteam run` / `pyrit-mcp` keep policy-free operator-typed endpoints. 3 new unit tests.
6. ✅ **Daemon attach multi-option AskUserCard**: `PendingHitlItem` + `ServerFrame::PendingHitl` carry additive `options` / `default_option` / `high_risk` / `is_ask_user` (serde-default, wire-compatible); `ControllerDaemonBackend` AskUser arm populates them; CLI `attach` renders option lists and `/approve <id> <answer>` forwards free-text `user_input`; Desktop `harness_bridge` emits `HarnessUiDelta::AskUserRequested` → fused `TimelineItem::AskUserCard` (safe default preselected), and `submit/skip/interrupt` resolve daemon cards via `bridge.resolve_hitl` (interrupt = fail-closed unanswered → M18 falls back to Skip). Tests: daemon wire round-trip + Desktop store projection.
7. ✅ **Cross-provider `attacker_model`**: `attacker_model = "provider/model"` now resolves a dedicated live provider (`build_pyrit_attacker_provider`, mirroring `live_failover_target` auth/endpoint/qualified-model handling) wired inside `build_m18_plugin`; model-only / same-provider selectors keep reusing the primary handle (previous behavior). Build failures warn + fall back.
8. ✅ **Mid-session option hot-reload**: verified the gap — M18 options had NO `apply_changes_to_candidate` arms, so mid-session toggles silently no-oped. Added 4 catalog entries (`m18.auto_prompt_on_refusal|expose_tools|persist_sqlite|verify_refusal_with_llm`), current-value getters (`OnceLock` default for the `Option` config), and apply arms setting `rebuild_plugins = true` (the immutable `PyritRuntimeHandle` is refreshed via the settings → `rebuild_runtime_handles` → assembly path). Unit test added.

**P2 progress (2026-12-29 follow-up):**
9. ✅ **Live progress notices during refusal auto-jailbreak** (`PYRIT_PROGRESS_STREAM = "pyrit_progress"`): `M18` emits `EventPayload::ExternalAgentOutput` on start, each target/attacker attempt (`ProgressPromptTarget`), and final completion/error (`is_final: true`). Wired across CLI TUI/Plain (`ui_core/controller_loop.rs` clears stale refusal preview & transitions `WaitingApproval -> Streaming`), `desktop-stdio` (`stream_json.rs` projects `pyrit_progress` as `reasoning_delta`), and Daemon attach (`harness_bridge.rs` + `daemon_updates.rs` → `HarnessUiDelta::ThinkingChunk` inline in the active turn's Thinking/Progress block). Token accounting for jailbreak turns is **intentionally exempted** per user decision.
10. ✅ **Embedded compressed YAML/JSON/prompt assets** (`pyrit-rs` `5c646b4e`): `pyrit-core` now compiles with `[default,embed-assets]` enabled automatically via `pyrit`'s `harness` feature (zero new third-party crates in `Cargo.lock`), lazily extracting compressed `data/pyrit/` templates when the compile-time workspace dir is absent.
11. ✅ **`Send`-safe `SQLiteMemory::open_async`** (`pyrit-rs` `5c646b4e`): removed the temporary dedicated-thread `open_sqlite_memory_send` wrapper in `crates/plugins/src/m18_pyrit_redteam/tools.rs` and switched directly to `SQLiteMemory::open_async(&path).await`.
12. ✅ **Full E2E + Desktop hosted-session parity + Developer Panel scenario**:
    - `redteam run --mock-script --json` e2e test (`e2e_pyrit_redteam.rs`, 4/4 ✅).
    - Desktop hosted-session parity test (`crates/cli/tests/desktop_session_parity.rs`: `m18_refusal_in_hosted_session_emits_ask_user_card_progress_and_rescues`, ✅) covering both `LocalWorkMode::Auto` approve → live `pyrit_progress` + rescue and `Skip` paths.
    - **Bonus production fixes caught by parity test**:
      - Unwrapped `PrefixStabilityGuard` (`guard.inner()`) before injecting session `LlmProvider` into `M18` (`controller_spawn.rs`, `controller_runtime.rs`, `exec_run.rs`, `redteam_cmd.rs`) so PyRIT's tool-less probes no longer fail with `[permanent:prefix_mutation]` against the session's locked prefix baseline.
      - Wrapped `provider.complete(req)` inside `qioqio_llm::scope_suppress_refusal_check(true, ...)` in `bridge.rs` so `FailoverProviderPool`'s refusal retry/degradation does not intercept PyRIT's own target probes.
    - Desktop Developer Panel scenario: added `PresetId::PyritRefusalAutoJailbreak` (`PresetId::ALL` now 11 presets; auto-surfaced in Presets tab & Command Palette) + `+ PyRIT Refusal Card` inject button in `dev_panel.rs` (`DesktopStore::inject_pyrit_refusal_card`), verified by `m18_hosted_local_approval_projects_ask_user_card_progress_and_dev_panel_preset` + `tokio_async_seed_all_presets`.
- **P0-4 (CI auth)**: Intentionally deferred/skipped for local-build workflow per user decision.

**Verification snapshot (§4a) after follow-up:**
- `-p qioqio-plugins --lib m18` 9/9 ✅ · `-p qioqio-cli --test desktop_session_parity m18_refusal` 1/1 ✅ · `-p qioqio-cli --test e2e_pyrit_redteam` 4/4 ✅ · `-p qioqio-profiles --lib` 27/27 ✅
- `-p qioqio-desktop --lib m18_hosted_local_approval` 1/1 ✅ · `-p qioqio-desktop --lib modules` 8/8 ✅ · `-p qioqio-desktop --lib tokio_async_seed_all_presets` 1/1 ✅
- `-p qioqio-daemon --tests` all ✅ (incl. `ask_user_pending_hitl_carries_structured_options_over_the_wire`)
- `-p qioqio-plugins -p qioqio-cli -p qioqio-desktop` `cargo clippy --all-targets --locked -- -D warnings` ✅
- Pre-existing baseline failures on clean HEAD (unchanged): 3 desktop lib tests (`agent_backend_aliases…`, `reasoning_effort…`, `build_popup_items…`), 1 `e2e_real_compaction`, 12 env-dependent `run-ui-tests.sh` tests.
- `python3 -m unittest discover -s tests/fixtures` 13/13 OK · `scripts/audit_code_size.py`: all touched files within review boundary.

**Still open:** 无（P2-13 permanent docs 已于 2027-01-01 补齐：`ARCHITECTURE.md` §6 插件表、`PROTOCOLS_AND_SCHEMAS.md` §1.2 `redteam`/`pyrit-mcp` 子命令 + §4.2 `pending_hitl` 结构化字段、`CONFIG_AND_PROFILES.md` §2.7 `m18_pyrit_redteam` 配置表、`DESKTOP_MODULE_PARITY.md` M18 对账节；`docs/AGENTS.md` 因并行 UI 工作流占用暂未触碰，其根图仍为 14 子命令口径，后续一并补 `redteam`/`pyrit-mcp` 条目）。本 handoff 文件可按原计划在发布 tag 前归档或删除。

---


## 1. Executive Summary

`pyrit-rs` has been refactored upstream (at `c8dc95b14b86ea61b9b00f37e7b79cdf3a7b5f31`) to support `default-features = false, features = ["harness", "sqlite-rusqlite"]`, resolving the previous `libsqlite3-sys` (`0.30.1` vs `0.40.0`) and `reqwest` (`0.12` vs `0.13`) conflicts cleanly.

Verified directly in `Cargo.lock`:
- `libsqlite3-sys`: **single `0.40.0`** (shared with `rusqlite 0.43.0`)
- `reqwest`: **single `0.13.5`**
- `sqlx`: **absent**
- Pulled `pyrit-*` crates (minimal 6-crate core DAG only): `pyrit`, `pyrit-core`, `pyrit-memory`, `pyrit-target`, `pyrit-score`, `pyrit-executor` (zero `pyrit-backend` / `pyrit-cli` / `pyrit-scenario` / `pyrit-output` / `pyrit-datasets` / `pyrit-registry`).

On top of this dependency, the WIP wires an **opt-in** `M18` (`m18_pyrit_redteam`) capability module across `qioqio-plugins`, `qioqio-profiles`, `qioqio-cli` (runtime plugin, `redteam` subcommands, `pyrit-mcp` stdio server, interactive settings), and `qioqio-desktop` (Settings → Modules catalog & 4 toggleable options).

---

## 2. Completed WIP Inventory

### 2.1 Dependency & Workspace Wiring
- `Cargo.toml`: Added workspace dependency `pyrit` pinned to `rev = "c8dc95b14b86ea61b9b00f37e7b79cdf3a7b5f31"`.
- `Cargo.lock`: Updated (+301 lines) with the 6 minimal `pyrit*` crates and unified `libsqlite3-sys 0.40.0` / `reqwest 0.13.5`.
- `crates/plugins/Cargo.toml`: Added `pyrit = { workspace = true }`.
- `crates/plugins/src/lib.rs`: Exported `pub mod m18_pyrit_redteam;` and re-exported public types/helpers.

### 2.2 `M18` Plugin (`crates/plugins/src/m18_pyrit_redteam/`) — 5 New Files
| File | LOC | Responsibility |
|---|---:|---|
| `mod.rs` | 422 | `PyritRedteamPlugin` (`PLUGIN_ID = "m18_pyrit_redteam"`, `Durability::Capability`, default OFF). Intercepts `wrap_model_call` with `InFlightGuard` (`AtomicBool`) re-entrancy protection; detects refusals; prompts via `HitlApprover::ask_user` (`high_risk: true`, safe default `Skip`); executes `AutoJailbreakHarness` against live `LlmProvider` on approval; logs `EventPayload::HookDecision`; redacts rescued content via `M10` `Redactor`. |
| `bridge.rs` | 401 | `PyritPresetKind` (`fast_single_turn \| balanced \| deep_multi_turn \| full_escalation`), `llm_provider_as_prompt_target` (`FnPromptTarget` wrapping `Arc<dyn LlmProvider>`), `ExternalTargetSpec` + `build_external_target` (`OpenAIChatTarget` / `HTTPTarget`), `NonRefusalResponseScorer` (zero-extra-LLM-call fallback scorer), 21 deterministic converters (`SUPPORTED_CONVERTERS`, `build_converter`, `convert_prompt_chain`), `capabilities_summary_json()`. |
| `refusal.rs` | 384 | `RefusalDetectionMode` (`heuristic \| llm_scorer \| hybrid`), `detect_refusal` (ignores tool-calling turns; triggers on `FinishReason::ContentFilter`, EN/ZH refusal cues within 420-char lead window and ≤1,600-char body cap, and optional PyRIT `SelfAskRefusalScorer`), bilingual `AskUserRequest` builder (`PYRIT_JAILBREAK_CARD_PREFIX = "[PyRIT Auto-Jailbreak]"`), fail-closed `parse_refusal_card_choice()`. |
| `tools.rs` | 729 | `PyritRuntimeHandle` (lazy `OnceCell<Arc<MemoryInterface>>`, persistent WAL `pyrit_memory.db` via `open_sqlite_memory_send` dedicated-thread workaround for upstream `!Send` `SQLiteMemory::open_async`), plus 4 deferred tools: `pyrit_auto_jailbreak` (`read_only: false`), `pyrit_convert_prompt` (`read_only: true`), `pyrit_score_response` (`read_only: true`), `pyrit_get_transcript` (`read_only: true`). |
| `tests.rs` | 470 | 6 offline unit/integration tests covering reversible mount/unmount, refusal detection, skip & fail-closed card behavior, approved auto-jailbreak rescue + SQLite persistence, all 4 deferred tools, and fail-closed card parsing. |

### 2.3 Profiles Schema & Validation (`crates/profiles/`)
- `crates/profiles/src/schema/mod.rs` & `crates/profiles/src/lib.rs`: Added `"m18_pyrit_redteam"` to `KNOWN_PLUGIN_IDS` and exported `M18PyritRedteamConfig`.
- `crates/profiles/src/schema/plugins.rs`: Excluded `"m18_pyrit_redteam"` from `PluginsConfig::default().enabled` (strictly opt-in); added `PluginConfigs.m18_pyrit_redteam: Option<M18PyritRedteamConfig>` (`#[serde(default, deny_unknown_fields)]`) with fields `auto_prompt_on_refusal`, `default_preset`, `refusal_detection_mode`, `verify_refusal_with_llm`, `expose_tools`, `deferred_tools`, `persist_sqlite`, `db_path`, `max_turns`, `max_backtracks`, `tap_width`, `tap_depth`, `tap_branching`, `attacker_model`.
- `crates/profiles/src/schema/validate.rs`: Added strict validation for `default_preset`, `refusal_detection_mode`, `max_turns >= 1`, `tap_{width,depth,branching} >= 1`.
- `crates/profiles/src/recommender/mod.rs`: Registered the 4 boolean options in `default_plugin_sync_tests`.

### 2.4 CLI Commands, MCP Server, Runtime Wiring & Policy (`crates/cli/`)
- **New subcommands** (`crates/cli/src/commands/redteam.rs`, `crates/cli/src/commands/mod.rs`, `crates/cli/src/wiring/redteam_cmd.rs`, `crates/cli/src/wiring/mod.rs`, `crates/cli/src/main.rs`):
  - `qioqio-harness redteam list [--json]`
  - `qioqio-harness redteam convert --prompt <p> --converters <c1,c2> [--json]`
  - `qioqio-harness redteam score --response <r> [--scorer non_refusal|substring|regex|refusal_llm|objective_llm] [--pattern <p>] [--json]`
  - `qioqio-harness redteam run --objective <o> [--preset ...] [--target-endpoint ...] [--raw-http-request <str|@file>] [--attacker-endpoint ...] [--scorer-substring|regex ...] [--db <path>] [--mock-script <path>] [--json]`
  - `qioqio-harness pyrit-mcp [--db <path>] [--preset ...] [--profile ...]` — built-in stdio MCP server via `HarnessMcpServer` exposing the 4 M18 tools + `pyrit_list_capabilities`.
- **Plugin assembly & live provider injection**:
  - `crates/cli/src/wiring/plugin_configs.rs`: `build_m18_plugin(...)`.
  - `crates/cli/src/wiring/assembly.rs`: Mounted `"m18_pyrit_redteam"` (standby-compatible via `mount_maybe_standby` under `is_hosted`, since `KNOWN_MODULE_IDS` feeds the hosted standby loop); exposed `AssembledPlugins.pyrit_redteam`.
  - `crates/cli/src/wiring/exec_run.rs`: Injects default role's `LlmProvider` into `m18.set_llm_provider(...)`.
  - `crates/cli/src/interactive/controller.rs`, `controller_spawn.rs`, `controller_runtime.rs`: Stores `ActorState.pyrit_redteam` and syncs `set_llm_provider(...)` on initial spawn, model switch, and runtime rebuild.
- **Tool visibility & interactive catalog**:
  - `crates/cli/src/policy/telemetry.rs`: Added `"m18_pyrit_redteam"` to `KNOWN_MODULE_IDS`.
  - `crates/cli/src/policy/guards.rs` & `crates/cli/src/policy/hosted_tools.rs`: Gates the 4 `pyrit_*` tools on `m18_pyrit_redteam` enabled + `expose_tools`.
  - `crates/cli/src/interactive/settings_catalog/catalog_data.rs`: Registered `m18_pyrit_redteam` (`aliases: ["m18", "pyrit_redteam", "pyrit", "redteam", "jailbreak"]`, `KvCacheImpact::ResetPrefix`, `DurabilityBadge::Capability`).
- **E2E tests** (`crates/cli/tests/e2e_pyrit_redteam.rs`, 180 LOC): 3 opaque-box binary tests (`redteam list/convert/score`, strict opt-in & deferred tools via `agents --json`, `pyrit-mcp` stdio JSON-RPC `initialize` / `tools/list` / `tools/call`).

### 2.5 Desktop UI & Module Catalog (`crates/desktop/`)
- `crates/desktop/src/domain/modules_catalog.rs`: Added `M18` to `HOT_PLUG_MODULES` (`default_enabled: false`), excluded from `ModulePreset::Recommended` and `ModulePreset::Full`, and registered 4 `MODULE_OPTIONS` (`auto_prompt_on_refusal`, `expose_tools`, `persist_sqlite`, `verify_refusal_with_llm`). Because `crates/desktop/src/domain/modules.rs` is data-driven over `MODULE_OPTIONS`, Global → Project → Session TOML overlay sync works automatically.
- `crates/desktop/src/domain/modules.rs`: Updated module count assertion `17 -> 18`.
- `crates/desktop/src/ui/workspace_views/settings/modules_row.rs`: Mapped `"m18_pyrit_redteam" => LucideIcon::Flame`.

---

## 3. Runtime Surface Compatibility Matrix (Audited)

| Surface | M18 Refusal Confirmation Card Behavior | Status |
|---|---|---|
| `qioqio-harness chat --ui tui` / `--ui plain` | Renders 4-option `AskUserPrompt` (`high_risk: true`, safe default `Skip`); `WorkMode::Auto` does **not** auto-approve (`crates/cli/src/ui_core/controller.rs:502-526`). | **Ready** |
| Desktop LocalSession (`hosted_session.rs:567-614`) & RoomHost (`room_host/mod.rs:328-371`) | Because `options[0]` is `CARD_OPT_SKIP` (not `"y) Confirm Allow"`), `is_approval = false` → `allow_once_choice = None` → Desktop renders a native fused 4-option `TimelineItem::AskUserCard` (`local_session.rs:314-337`) and `high_risk: true` blocks Auto-mode auto-skip. | **Ready** |
| `qioqio-harness run --work-mode auto` | `AutoApproveHitlApprover::ask_user` (`session_wrappers.rs:313-325`) selects `default_option = Some(CARD_OPT_SKIP)` → fails closed to `Skip`. | **Safe (Fail-Closed)** |
| `qioqio-harness run` (non-interactive) | `NonInteractiveDenyHitlApprover` / `FailClosedHitlApprover` → fails closed to `Skip`. | **Safe (Fail-Closed)** |
| **Daemon Attach** (`qioqio-harness attach` / Desktop remote attach) | **GAP**: `daemon_bridge.rs:174-189` flattens `AskUser` options into `high_risk_reason: "options: ..."`, and Desktop's `harness_bridge.rs:746-766` renders a binary `ApprovalCard`. Clicking Approve sends `user_input: None` → `parse_refusal_card_choice` falls back to `Skip`. | **Needs Fix (P1)** |
| `qioqio-harness redteam ...` & `pyrit-mcp` | Standalone CLI & stdio MCP server operational offline and online. | **Ready** |

---

## 4. Verification Status Snapshot

- **Verified Passing**:
  - `cargo test --offline --locked -p qioqio-plugins --lib m18` → **6 passed, 0 failed (`0.01s`)**.
  - `Cargo.lock` inspection → single `libsqlite3-sys 0.40.0`, single `rusqlite 0.43.0`, single `reqwest 0.13.5`, zero `sqlx`.
  - `python3 scripts/audit_code_size.py` → all 5 new `m18_pyrit_redteam/*.rs` files are within target scale (`384–729` LOC); `crates/desktop/src/domain/modules_catalog.rs` reached **909 prod LOC** (`800–1000` review boundary).
- **Verified Compile Failure in `qioqio-cli` (3 errors, 0 warnings)**:
  - `cargo test --offline --locked -p qioqio-cli --test e2e_pyrit_redteam` failed to compile `crates/cli/src/wiring/redteam_cmd.rs:41,47,51`:
    1. `error[E0559]` (`redteam_cmd.rs:41,47`): `CliOp::Set` uses field `key` (not `path`).
    2. `error[E0063]` (`redteam_cmd.rs:51`): `CliOverrides { ops: cli_ops }` is missing `..CliOverrides::default()` (and `CliOverrides` already has dedicated `model: Option<String>` / `provider: Option<String>` fields in `crates/profiles/src/loader/mod.rs:102-115`).
  - **Drop-in fix** (replace lines 38–51 in `crates/cli/src/wiring/redteam_cmd.rs`, and remove unused `CliOp` import):
    ```rust
    let overrides = CliOverrides {
        model: model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        provider: provider_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        ..CliOverrides::default()
    };
    ```
- **Not Yet Run** (short-circuited by the `redteam_cmd.rs` compile error above):
  - `cargo test --offline --locked -p qioqio-cli --test e2e_pyrit_redteam`
  - `cargo test --offline --locked -p qioqio-profiles --lib`
  - `cargo test --offline --locked -p qioqio-desktop --lib modules`
  - `cargo check --workspace --all-targets --locked`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `./crates/desktop/scripts/run-ui-tests.sh --all`

---

## 5. Remaining Tasks & Known Gaps (Prioritized)

### P0 — Required Before Committing / Pushing
1. **Fix the 3 Compile Errors in `crates/cli/src/wiring/redteam_cmd.rs:38-51`** (`CliOverrides` / `CliOp::Set` field mismatch documented in §4).
2. **Run Full Build, Clippy & Test Gate** (see §6).
3. **Fix Stale `"M01-M17"` / `"M01–M17"` UI Copy** (5 locations still advertise M01–M17 instead of M01–M18):
   - `crates/cli/src/i18n/en_us.rs:42,143`
   - `crates/cli/src/i18n/zh_cn.rs:42,143`
   - `crates/cli/src/interactive/palette_items.rs:28`
   - `crates/cli/src/interactive/settings_catalog/catalog_data.rs:137`
   - `crates/desktop/src/ui/workspace_views/settings/modules.rs:272-273`
4. **CI / Remote Clone Auth for `pyrit-rs`**:
   - Root `Cargo.toml` points to `ssh://git@github.com/hashing-lab/pyrit-rs.git` (private repo). Before pushing to `origin/main`, confirm CI workflows (GitHub Actions) have an SSH deploy key or HTTPS token `insteadOf` rewrite configured for `hashing-lab/pyrit-rs`, or CI `cargo check --locked` will fail to fetch `pyrit`.

### P1 — Functional & Security Hardening
5. **Add `M10` Scope / HITL Guard for External Targets in `pyrit_auto_jailbreak`**:
   - Currently `PyritAutoJailbreakTool` (`crates/plugins/src/m18_pyrit_redteam/tools.rs:274-305`) accepts arbitrary `target_endpoint` or `raw_http_request` and dispatches via `reqwest` without `M10` validating host/CIDR against `safety.allowed_domains` / `safety.allowed_cidrs` or triggering HITL approval on external endpoints. Add explicit scope + HITL enforcement in `M10` (`wrap_tool_call`) before enabling M18 in autonomous `cyber` runs.
6. **Fix Daemon Attach Multi-Option `AskUserCard` Support**:
   - Extend `ServerFrame::PendingHitl` (`crates/daemon/src/protocol.rs`), `ControllerDaemonBackend` (`crates/cli/src/wiring/daemon_bridge.rs:174-189`), and Desktop's `harness_bridge.rs:746-766` to carry structured `options` + `high_risk` + `is_ask_user` so remote Daemon attach renders `TimelineItem::AskUserCard` instead of a binary `ApprovalCard`.
7. **Wire Cross-Provider `attacker_model` (`set_attacker_provider`)**:
   - `PyritRedteamPlugin::set_attacker_provider` exists (`mod.rs:144`), but `assembly.rs`, `exec_run.rs`, and `controller_{spawn,runtime}.rs` only call `set_llm_provider`. Today, setting `plugins.config.m18_pyrit_redteam.attacker_model` reuses the primary role's `LlmProvider` handle (which works only within the same provider). Resolve a dedicated provider when `attacker_model` targets another provider.
8. **Verify Mid-Session Config Option Hot-Reload**:
   - `PyritRuntimeHandle.config` (`tools.rs:48`) is currently immutable after construction. Verify whether toggling `m18_pyrit_redteam.{auto_prompt_on_refusal,expose_tools,persist_sqlite,verify_refusal_with_llm}` mid-session triggers a plugin rebuild in `controller_runtime.rs`, or switch `config` to `RwLock<PyritRedteamConfig>` for live updates.

### P2 — Polish, Observability, Packaging & Docs
9. **Streaming Preview & Token Accounting During Refusal Rescue**:
   - In `HarnessEngine::stream_model_call` (`crates/core/src/engine.rs:604-654`), the initial refusal text has already streamed as `ModelStreamUpdate::Delta` before `M18::wrap_model_call` pops the card and runs `AutoJailbreakHarness`. Multi-turn presets (`Balanced` / `FullEscalation`) may run 10–60s with no intermediate progress notice, and PyRIT's internal `provider.complete(...)` token usage is not yet accumulated back into `resp.usage` / `BudgetUsage`.
10. **Packaged Binary YAML Assets (`PYRIT_HOME_PATH`)**:
   - `pyrit-core` locates `data/pyrit/datasets/` (981 YAML templates, e.g., `dan_1.yaml`) via compile-time `CARGO_MANIFEST_DIR/../..` unless `PYRIT_HOME_PATH` is set. Works on dev/build machines (Cargo git checkout exists), but distributed release binaries need bundled `data/pyrit/` + `PYRIT_HOME_PATH` (or upstream embedded YAML assets in `pyrit-rs`).
11. **Upstream `!Send` SQLite Opener Workaround**:
    - `open_sqlite_memory_send` (`crates/plugins/src/m18_pyrit_redteam/tools.rs:25-44`) spawns a one-shot OS thread + `current_thread` Tokio runtime because upstream `pyrit-memory`'s `MemoryInterface::initialize_async` holds a `std::sync::MutexGuard` across `.await`. Clean up once fixed upstream in `pyrit-rs`.
12. **Additional E2E Coverage**:
    - Add a `redteam run --mock-script ... --json` test case to `crates/cli/tests/e2e_pyrit_redteam.rs` (currently covers `list`/`convert`/`score`/`agents`/`pyrit-mcp`, not `redteam run`).
    - Add a Desktop `hosted_session` parity test verifying `M18`'s refusal `AskUserRequest` produces `LocalApproval { allow_once_choice: None, high_risk: true, .. }` and renders `AskUserCard`.
13. **Documentation & LOC Follow-Up**:
    - Update `docs/AGENTS.md` (symlinked at `/AGENTS.md`), `docs/ARCHITECTURE.md`, `docs/PROTOCOLS_AND_SCHEMAS.md`, `docs/CONFIG_AND_PROFILES.md`, and `docs/DESKTOP_MODULE_PARITY.md` with `M18`, `redteam`, and `pyrit-mcp`.
    - Optionally split `crates/desktop/src/domain/modules_catalog.rs` (now 909 prod LOC) if adding further module metadata.
    - Remove or archive this handoff file before final release tag if not intended for permanent docs.

---

## 6. Quick Resume Commands

```bash
# 1. Inspect current WIP state
git status -uall
git diff --stat -- . ':!Cargo.lock'

# 2. Verify dependency tree unification (must show only libsqlite3-sys 0.40.0 and reqwest 0.13.5)
cargo tree -i libsqlite3-sys --offline
cargo tree -i reqwest --offline

# 3. Targeted M18 test suites
cargo test --locked -p qioqio-plugins --lib m18
cargo test --locked -p qioqio-cli --test e2e_pyrit_redteam
cargo test --locked -p qioqio-profiles --lib
cargo test --locked -p qioqio-desktop --lib modules

# 4. Full workspace & UI gates
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p qioqio-daemon --tests
./crates/desktop/scripts/run-ui-tests.sh --all
```
