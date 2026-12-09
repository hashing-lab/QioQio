# Changelog

All notable changes to QioQio are documented in this file.

This repository follows [Semantic Versioning 2.0.0](https://semver.org/) with unbounded `0.y.z` minor progression (`0.8.0 -> 0.9.0 -> 0.10.0 -> 0.11.0 -> ...`). Reaching `0.9.x` never auto-rolls into `1.0.0`; `1.0.0` is reserved for an explicit milestone decision.

## [Unreleased]

## [0.8.0] - 2026-12-06

### Added
- Unified 20-crate Rust workspace (`qioqiod` service root, Harness runtime, Gateway engine, and pure-Rust GPUI `qioqio-desktop` with zero Tauri/WebView).
- Verified 5/5 live external ACP coding agents (`claude-agent-acp`, `pi-acp`, `zcode-acp-server`, `agy acp`, `codex-acp`) with persistent single-owner workers and streaming telemetry.
- Native `LlmProvider::stream()` end-to-end pipeline, headless `chat --print --output-format stream-json`, and multi-endpoint `provider/model` failover.
- Real Git Worktree threads, `/compare` parallel dispatch, local `$skill` discovery, remote daemon pairing, and Gateway `GatewayAuthority` read-through credential migration (`auth status`, `auth migrate-gateway`, `doctor`).
- Permanent `disabled` anti-abuse redlines (`QioQio 不支持滥用`) for vendor-prohibited reverse proxies.

## [0.7.6] - 2026-12-02

### Added
- Codex CLI feature parity and interactive UX enhancements.

## [0.7.5] - 2026-12-02

### Changed
- Incremental harness polish and stabilization release.

## [0.7.0] - 2026-11-30

### Added
- Ungated redteam regression gates, `rmux-sdk` + `vt100` mux session upgrade, `/curate` evolution closed loop, repo-wide file split, and DVD-v4 benchmark skill.

## [0.6.0] - 2026-11-29

### Added
- Daemon CLI glue integration, interactive pickers, Pi models-store auth, and calibrated documentation.

## [0.5.0] - 2026-11-28

### Added
- Dual-mode CLI UX, i18n, auth scanner, command palette, `/tree` rewind, and `/distill`.

## [0.4.0] - 2026-11-28

### Added
- Dual-mode interactive chat (TUI + rustyline REPL), zero-arg launch, auto-config, and environment defaults.

## [0.3.0] - 2026-11-28

### Added
- Security audit fixes, `replay --stats`, offline eval runner, and Deletion Test suite.

## [0.2.0] - 2026-11-28

### Added
- OS native sandbox confinement (`rightkit-sandbox`), `ScopedNetProxy`, slim M10 safety guard, `code_mode` onion hooks, and ACP audit/progress fixes.

## [0.1.1] - 2026-11-27

### Fixed
- `pi-acp` MCP configuration handling, M10/planner polish, and stderr progress forwarding.

## [0.1.0] - 2026-11-27

### Added
- Initial `qioqio-harness` 9-crate Rust 2024 agent harness release.
