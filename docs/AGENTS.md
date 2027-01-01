# AGENTS.md — qioqio-harness Repository Navigation Map

Rust Edition 2024 11-crate workspace (`qioqio-*`, binaries `qioqio-harness` & `qioqio-desktop`, env `QIOQIO_*`). Zero RAG/vector DBs; zero `cdylib`.

## Workspace Crates (`crates/`)
- `crates/core/` (`qioqio-core`): Frozen microkernel. `EventEnvelope`/`JsonlTreeEventLog`, `LlmProvider`, `ToolRegistry`, `BlackboardStore`, `SandboxProvider`, `HarnessPlugin`, `PluginManager`, `HarnessEngine`. Zero third-party SDK types.
- `crates/llm/` (`qioqio-llm`): `GenaiLlmProvider` (`genai 0.7.5`), `PrefixStabilityGuard`, `ReasoningSandwichProvider`, `FailoverProviderPool`, `MockLlmProvider`.
- `crates/sandbox/` (`qioqio-sandbox`): `LocalProcessProvider`, `GitWorktreeProvider` (+ serial `WorktreeMergeQueue`), `DockerProvider` (forbids `docker.sock`), `os_sandbox` (`rightkit-sandbox`), `net_proxy` (`ScopedNetProxy`), `SnapshotCapable`.
- `crates/tools/` (`qioqio-tools`): `read`, `write`, `hashline_edit`, `apply_patch`, `bash_pty`, `mux_session` (tmux/rmux-sdk/vt100, chunked IO, `wait_for`), `spawn_subagent`, `audited_rg`, `ast_grep_wrapper`, `ToolScheduler`, `ToolSearchTool`, `CodeModeTool`.
- `crates/adapters/` (`qioqio-adapters`): `NativeExecutor`, `AcpAgentAdapter` (ACP v1), `BlackboardMcpServer` & `McpToolAdapter` (`rmcp`), `GenericCliAdapter`.
- `crates/plugins/` (`qioqio-plugins`): `m01_exact_search`..`m13_output_compressor` (incl. slim `m10_safety_guard/`), `JsonlGitStore`, `SqliteWalStore`.
- `crates/daemon/` (`qioqio-daemon`): Background session daemon server, local IPC (`.sock`/Named Pipe), `--stdio`, WebSocket, outbound redactor, webhook notifier, incremental attach/detach client.
- `crates/profiles/` (`qioqio-profiles`): 5-layer TOML loader (`$unset`/`$append`, `$QIOQIO_HOME`, `UserAuxConfig`), 4-D `TaskRecommender`.
- `crates/evals/` (`qioqio-evals`): Offline ablation & Deletion Test runner (`Pass@1`, `pass^k`, comparison delta).
- `crates/cli/` (`qioqio-cli` -> `qioqio-harness`): 14 CLI subcommands (incl. headless `compact` & `curate`), `src/{commands/,auth/,i18n/,policy/,wiring/}`, `src/ui_core/` (headless protocol & `ComposerCore`), `src/ui_iocraft/` (`iocraft` + `syntect` inline streaming UI), `src/interactive/` (`InteractiveSessionController`, `LiveEngineBackendHook`, `ChannelHitlApprover`, `rustyline` plain REPL, `SharedLogSink`, `interception`, `distill`), opaque-box `e2e_*` suites (`tests/`).
- `crates/desktop/` (`qioqio-desktop` -> `qioqio-desktop`): GPUI + `gpui-kit` native desktop client (`TitleBar`, `Sidebar`, `ChatView`, `MessagesTimeline`, `ChatComposer`, `DiffPanel`, `ThreadTerminalDrawer`, `WebPanel`, `CommandPalette`, `SettingsModal`, `GitModal`) with a 5-tab Developer Panel, 10 mock presets, `rusqlite` WAL persistence, TOML config, `reqwest` mock transport, `tracing` ring logs, `pulldown-cmark`, `tree-sitter`, and `alacritty_terminal`.

## Profiles, Evals & Fixtures
- `profiles/models/`: `claude.toml`, `openai-codex.toml`, `deepseek-gemini.toml`.
- `profiles/scenarios/`: `software-dev.toml`, `code-audit.toml`, `pentest-ctf.toml`, `general-collab-proposal.toml`.
- `skills/`: built-in read-only `smart-contract-audit/SKILL.md` (DVD-v4 bench-driven), `ctf-pentest/SKILL.md`.
- `evals/`: `core_regression_suite.json` (7-task offline regression & Deletion Test suite), DVD-v4 10-task bench + GEPA engine assets, `overlays/`, `mocks/`.
- `tests/fixtures/`: `mock_acp_agent.py` (offline ACP v1 + MCP client), `test_mock_acp_agent.py` (12 unit tests).
- `docs/`: `ARCHITECTURE.md` (system design), `REDTEAM_AUDIT_REPORT.md` (23 confirmed bugs + 131 ungated regression gates), `AGENTS.md` (this <=100-line map, symlinked at `/AGENTS.md`), `CONFIG_AND_PROFILES.md` (5-layer TOML & env vars), `EVALS_AND_DELETION_TEST.md` (eval & M12 ablation SOP), `EVAL_BASELINE_REPORT.md` (core suite Deletion Test report), `EXTENDING.md` (`SKILL.md` / `/distill` & plugins), `SECURITY_AND_SANDBOX.md` (M10/HITL/sandbox), `EXTERNAL_AGENTS.md` (ACP/CLI), `PROTOCOLS_AND_SCHEMAS.md` (CLI/MCP/events).
- Root: `README.md` (5-min quickstart), `DELIVERY_SUMMARY.md` (initial milestone archive).

## CLI Subcommands (`qioqio-harness`)
- `setup` (5-step interactive onboarding, locale, cross-agent credential scan & `$QIOQIO_HOME/credentials.toml`)
- `run --profile <p> [--model-profile <m>] [--profile-overlay <f>] --prompt <t> [--workdir <d>] [--mock-script <j>] [--disable-scaffolds] [--untrusted-repo] [--session-dir <d>] [--json]`
- `chat [--profile <p>] [--model-profile <m>] [--profile-overlay <f>] [--profiles-dir <d>] [--workdir <d>] [--session-dir <d>] [--resume <p>] [--ui auto|tui|plain] [--prompt <t>] [--mock-script <j>] [--disable-scaffolds] [--model <id>] [--provider <p>] [--sandbox <k>] [--untrusted-repo]`
- `daemon [--workdir <d>] [--session-id <id>] [--profile <p>] [--ipc-path <p>] [--stdio] [--ws <addr>] [--token <t>] [--webhook <url>]`
- `compact <--session-dir <d> | --log <p>> [--target-tokens <n>] [--keep-recent <n>] [--request-id <id>] [--token <t>] [--json]`
- `attach <target> [--token <t>] [--from-seq <n>] [--ui auto|tui|plain] [--prompt <t>]`
- `recommend --task <t> [--mode deterministic|llm] [--mock-script <j>] [--json]`
- `replay --log <events.jsonl> [--head <event_id>] [--stats] [--json]`
- `tree --log <events.jsonl> [--rollback <event_id>] [--json]`
- `agents [--profile <p>] [--model-profile <m>] [--profile-overlay <f>] [--disable-scaffolds] [--json]`
- `bb <read|write|claim|release|list> --store <path> [--backend jsonl|jsonl_git|sqlite|sqlite_wal] [--json]`
- `bb-mcp --blackboard <path> [--backend jsonl|jsonl_git|sqlite|sqlite_wal] [--default-lease-secs <n>]`
- `eval --suite <manifest.json> [--disable-scaffolds] [--compare-deletion] [--out <path>] [--format json|markdown] [--json]`
- `schedule <list|add|update|pause|resume|delete|run|history> [--workdir <d>] [--json]`

## Verification Commands
```bash
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p qioqio-daemon --tests
cargo test --locked -p qioqio-cli --test e2e_real_compaction --test e2e_ux_tier1
python3 -m unittest discover -s tests/fixtures -p 'test_*.py' -v
```

## Architecture Discipline & Session Boundaries
1. **Single Authoritative Session Owner**: Writers acquire persistent canonical `SessionWriteLock` (`<canonical_log>.lock`) before opening/restoring `events.jsonl` and hold through atomic `.head` commit; standalone `compact` routes to live Daemon IPC when owned (`--request-id` idempotent) and standalone `run`/`chat`/`tree --rollback` fail closed on ownership conflict.
2. **Three-Layer Data Separation**: Keep `Conversation History` (`events.jsonl` append-only), `Active Context` (`CompactionCheckpoint`-based window; fail-closed `.head` recovery), and `Timeline Projection` (`TimelineItem::ContextCompaction` keyed by full `checkpoint_event_id`, single-tx SQLite commit, read-only lineage reconciliation on reopen/select/turn-complete/rollback) strictly separate.
3. **Truthful Accounting & Capabilities**: Separate single-request `last_input_tokens`, turn-total `last_turn_input_tokens`, owner `active_context_tokens_est` (live `ServerFrame::StatusUpdate`), and `Unknown` (`None`) windows (v5 migration clears legacy v3 placeholders preserving `timeline_items`); advertise compaction as `Supported | Unsupported | ProbeFailed | Unknown`.
4. **Persistence-Verified Commit**: Reject compaction during active turns, queue Desktop turns during `compaction_in_flight`, and roll back uncommitted UI state on DB failure. Legacy pre-`a085b06` embedded-history `UserInput` records are preserved verbatim; Unified Daemon (`qioqiod`) restart recovery remains a tracked follow-up.

## Review, SKILL Stability & Edge-Case Policy
- **Review Focus (Underlying Mechanisms First)**: Prioritize verifying core runtime mechanics for broken links, privilege/isolation bypasses, secret leaks, resource/FD/orphan leaks, timeout/boundary inversions, and permanent deadlocks (e.g. `bash_pty` auto-detach, `mux_session`, lease/session lifecycle).
- **SKILL Stability (Keep SKILL, Stop Endless Tweaking)**: Retain `skills/` playbooks for fast route discovery, but relax fragile hard-block regex fences in favor of runtime self-healing (`Auto-Detach`/tool guardrails) and keep only objective facts, interface contracts, and simple wide-trigger imprints bounded by engine caps (`decay_turns: 1`, `max_active_imprints_per_turn`).
- **Incremental Knowledge Only**: Do NOT tweak main `SKILL.md` / imprint regexes from static speculation; modify main skills only on verified live-run blockers or interface changes, and append new domain lessons exclusively to additive offline KB indices or on-demand `references/*.md` appendices.
- Keep security/policy guards (`m10_safety_guard/`, `policy/`, `acp.rs`) practical and aligned with stated requirements; do NOT loop on exotic adversarial lexing/micro-edge-case bypasses once core functional & safety tests pass.

## Compliance & Anti-Abuse Redlines (Hard Rule — Antigravity Only)
- **NEVER reverse-proxy Antigravity**. This redline applies specifically to **Antigravity** (`antigravity` / `agy`).
- Forbidden for Antigravity: extracting/reusing local Antigravity IDE/CLI OAuth tokens, Keyring/SQLite/encrypted credential files, embedding hardcoded Antigravity `clientSecret`, spoofing official Antigravity client headers, or relaying Antigravity subscriptions into third-party API pools.
- Allowed Antigravity channel: official local ACP protocol adapter (`agy acp`) only.
- **UI Rule**: The Antigravity reverse-proxy entry may be shown in Desktop UI **strictly in `disabled` state** with hover tooltip `"QioQio 不支持滥用"` and zero enable/bypass controls.

## Desktop Brand Themes & UI Design Principles (Locked — Pure Rust GPUI)
- **Native-Only Rule & Web Preview Viewport Exception**: `crates/desktop/` MUST keep 100% of app UI (chrome, toolbars, console drawer, overlays, settings) in native Rust + GPUI + `gpui-kit = "=1.2.0"`. NEVER embed WebView/HTML/React/Tailwind for app UI or replace live business data with mock/demo fixtures. The sole narrow exception is the right-dock external web preview viewport (`DockItem::Web` / `RightDockTab::Web`), which hosts `wry`/`WKWebView` on macOS (hidden behind cached snapshots whenever overlays cover the workspace) or offscreen CDP Chromium `RenderImage` streaming on Linux (`http://`/`https://` allowlist only).
- **3-Family Theme System (Do NOT Overwrite or Delete QioQio Brand Themes)**:
  - **Light**: `#FFFFFF` canvas, `#F5F5F5` sidebar, `#202124` ink, `#26282C` graphite accent.
  - **Night**: `#08090A` canvas, `#101112` sidebar, `#151617` surface, `#F1F1F1` ink, `#E4E5E8` silver accent.
  - **QioQio Signature (Default Family)** with `Cream` (`#FAF7F2` canvas, `#F1ECE5` sidebar, `#FFFCF8` surface, `#22252C` ink, `#326DA0` accent, `#E3EDF5` active row), `Midnight` (`#15181D` canvas, `#191C21` sidebar, `#20242B` surface, `#F3ECE3` ivory ink, `#78B4E5` accent, `#263748` active row), and `Follow System` (`System`).
- **Locked Layout & Restraint**:
  - Workspace sidebar defaults to a `60px` navigation rail (New Thread / Home / Projects / Assets / Schedules / More / bottom Settings) plus a resizable `248px` list (Home shows chronological rows, Projects groups by folder) using concise single-concept Scheme A labels (avoiding `A 与 B` / `A & B` compounds).
  - **Settings Navigation (Persistent Rail + Reused Sidebar)**: Entering `Settings` keeps the persistent `60px` navigation rail visible alongside a `264px` Settings sidebar containing `← Back` + live search (`settings-nav-search`) + grouped vertical navigation (`Preferences` / `Capabilities` [`Models` (3 sub-tabs), `Skill`, `MCP`, `Extensions` (3 sub-tabs), `Modules`] / `Runtime` / `Workspace` / `System`), keeping the Workspace sidebar distraction-free while preserving pinned right-hand Inspectors inside `Models`.
  - Capsule-free empty-thread quick actions below the centered Composer, silent immediate auto-save for appearance/language (no repetitive toast popups), and `./crates/desktop/scripts/run-ui-tests.sh --all` + `palette.fonts.*` (zero hardcoded font sizes).

## Engineering Quality & Multi-Agent Governance
- **Domain-Agnostic Generic Modules (Hard Rule)**: Non-domain-specific Rust modules (`crates/core/`, `crates/llm/`, `crates/tools/`, generic plugins in `crates/plugins/`, and `crates/cli/src/wiring/`) MUST NEVER hardcode domain-specific magic strings, keyword wordlists, or prose-guessing heuristics (e.g. `flag{`, `ctf{`, `ffuf`, `robots`, `admin`, `"0 hits"`, `"fully static"`, `"vulnerable"`). Drive state transitions via explicit typed enums/fields (`ReopenScope`, `EvidenceKind`, config parameters); keep domain tactics strictly in `skills/*/SKILL.md`, scenario TOML profiles, or explicitly domain-named modules.
- **File Scale & Audit**: Target `100–500` lines/file (`>800` review boundary, `>1,000` split by domain/ownership, `>2,000` high maintenance risk unless justified by protocol/fixture/generated code). Run `python3 scripts/audit_code_size.py` to track production vs test LOC without artificial splitting or visibility widening.
- **SSOT & Anti-Patch Discipline**: Before adding `>=60` net lines to an existing `>1,000`-line file or duplicating any parsing/mapping/policy rule across 2+ files, extract one cohesive SSOT helper/submodule first, decompose functions `>150` lines, run `python3 scripts/audit_code_size.py --diff`, and keep commits single-concern per subsystem (never bundle unrelated crates).
- **Test Separation**: Inline `#[cfg(test)]` under `100` lines may stay inline; `>=200` lines should use `#[cfg(test)] mod tests;` child modules preserving 1:1 assertions and private-item access.
- **Desktop Boundaries**: Keep shared controls in `crates/desktop/src/ui/controls.rs` and `ControlMetrics` in `theme/palette.rs` (zero `.xsmall()`, zero hardcoded font sizes); keep split modules (`ui/{shell,sidebar,messages_timeline,composer,workspace_views}/`, `state/app_state/`) separated cleanly so parallel agents avoid merge hotspots.
- **UI Gate**: Run `./crates/desktop/scripts/run-ui-tests.sh --all` and `./crates/desktop/scripts/capture-headless.sh` for control/layout changes.
- **Desktop Restart (`wayland-rdp`, 3-Binary Sync)**: Rebuild all 3 release binaries together (`cargo build --release --locked -p qioqio-desktop -p qioqio-cli -p qioqiod`), stop old `qioqio-desktop`/`qioqiod` processes, and launch detached via `setsid -f env XDG_SESSION_TYPE=wayland XDG_RUNTIME_DIR=/run/user/$(id -u) DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$(id -u)/bus WAYLAND_DISPLAY=wayland-rdp <target-dir>/release/qioqio-desktop </dev/null >/tmp/qioqio-desktop.log 2>&1` (never plain `nohup ... &`, which gets reaped when a tool shell exits); verify survival (`PPID=1`) and `wayland-rdp` connection (`ss -xp`) in a separate follow-up check.

## Versioning & Automated Releases
- Root `Cargo.toml` `[workspace.package].version` is the SSOT (`0.y.z` minor is unbounded: `0.9 -> 0.10 -> 0.11`; `1.0.0` requires explicit `major`/`--to`); all 20 crates MUST keep `version.workspace = true`.
- Use `python3 scripts/version.py {current|next|check|bump|release|notes}` (see `docs/VERSIONING.md`) to synchronize `Cargo.toml`, `Cargo.lock`, `gateway/extension/manifest.json`, and `CHANGELOG.md`; CI enforces `version.py check` and release tags require matching `--tag` + changelog entry.

## Private Benchmark Suite Boundary (Sibling Repo)
- Benchmark Dockerfiles, TSec/Arena orchestrators, container launchers, cheatsheets, seed packs, and runtime data live strictly outside this repo in the private sibling repo `../qioqio-bench` (overridable via `QIOQIO_BENCH_DIR`).
- **Hard Rule**: NEVER add or commit `infra/cyber-docker/`, `.env.*.local`, `*.ovpn`, `.tsec-data*`, `.arena-data*`, or benchmark image exports into `qioqio-harness` (enforced by `.git/hooks/pre-push`); optional cross-repo tests/scripts MUST resolve `QIOQIO_BENCH_DIR` / `../qioqio-bench` and skip cleanly when absent.
- Build and run benchmark images from `../qioqio-bench` (`./build.sh --with-tsec`, `./run-tsec.sh`, `./run-arena.sh`), which auto-detects `../qioqio-harness` (or `QIOQIO_REPO` / `--repo`).
