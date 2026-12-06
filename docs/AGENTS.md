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
- `crates/cli/` (`qioqio-cli` -> `qioqio-harness`): 13 CLI subcommands (incl. headless `curate`), `src/{commands.rs,auth/,i18n/,policy/,wiring/}`, `src/ui_core/` (headless protocol & `ComposerCore`), `src/ui_iocraft/` (`iocraft` + `syntect` inline streaming UI), `src/interactive/` (`InteractiveSessionController`, `LiveEngineBackendHook`, `ChannelHitlApprover`, `rustyline` plain REPL, `SharedLogSink`, `interception`, `distill`), opaque-box `e2e_*` suites (`tests/`).
- `crates/desktop/` (`qioqio-desktop` -> `qioqio-desktop`): GPUI + `gpui-kit` desktop client replicating the T3 Code UI (`TitleBar`, `Sidebar`, `ChatView`, `MessagesTimeline`, `ChatComposer`, `DiffPanel`, `ThreadTerminalDrawer`, `CommandPalette`, `SettingsModal`, `GitModal`) with a 5-tab Developer Panel, 10 mock presets, `rusqlite` WAL persistence, TOML config, `reqwest` mock transport, `tracing` ring logs, `pulldown-cmark`, `tree-sitter`, and `alacritty_terminal`.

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
- `attach <target> [--token <t>] [--from-seq <n>] [--ui auto|tui|plain] [--prompt <t>]`
- `recommend --task <t> [--mode deterministic|llm] [--mock-script <j>] [--json]`
- `replay --log <events.jsonl> [--head <event_id>] [--stats] [--json]`
- `tree --log <events.jsonl> [--rollback <event_id>] [--json]`
- `agents [--profile <p>] [--model-profile <m>] [--profile-overlay <f>] [--disable-scaffolds] [--json]`
- `bb <read|write|claim|release|list> --store <path> [--backend jsonl|jsonl_git|sqlite|sqlite_wal] [--json]`
- `bb-mcp --blackboard <path> [--backend jsonl|jsonl_git|sqlite|sqlite_wal] [--default-lease-secs <n>]`
- `eval --suite <manifest.json> [--disable-scaffolds] [--compare-deletion] [--out <path>] [--format json|markdown] [--json]`

## Verification Commands
```bash
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 -m unittest discover -s tests/fixtures -p 'test_*.py' -v
```

## Review & Edge-Case Policy
- Keep security/policy guards (`m10_safety_guard/`, `policy/`, `acp.rs`) practical and aligned with stated requirements.
- Do NOT iterate on exotic adversarial lexing, URI-chaining, or micro-edge-case bypasses (e.g. multi-round Challenger loops) once core functional & safety tests pass; lock the current boundary and advance to remaining milestones.

## Compliance & Anti-Abuse Redlines (Hard Rule)
- **NEVER reverse-proxy Antigravity** (or any vendor/subscription channel explicitly classified as abuse / ToS violation by the official provider).
- Forbidden: extracting/reusing local IDE/CLI OAuth tokens, Keyring/SQLite/encrypted credential files (`antigravity`, `claude` subscription OAuth relay, `cursor`, `zcode`, `workbuddy`, etc.), embedding hardcoded third-party `clientSecret`, spoofing official client headers, or relaying personal subscriptions into third-party API pools.
- Allowed channels only: official API keys, ToS-compliant public OAuth/Device Auth, or official local protocol adapters (e.g. `agy acp`).
- **UI Rule**: Abuse-blocked proxy/subscription entries (e.g. Antigravity reverse proxy) may be shown in Desktop UI **strictly in `disabled` state** with hover tooltip `"QioQio 不支持滥用"` and zero enable/bypass controls.
