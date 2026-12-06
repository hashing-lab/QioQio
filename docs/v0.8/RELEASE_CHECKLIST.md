# QioQio v0.8 Unified Architecture — Release, Migration & Rollback Checklist

Updated: 2026-12-06 | Version: `0.8.0` | Branch: `main` (`origin/main` @ `git@github.com:hashing-lab/QioQio.git`)

## 1. Unified Build & Startup Verification

### Build Unified Binaries
```bash
cargo build --release -p qioqiod -p qioqio-cli -p qioqio-desktop
```

Produces:
- `target/release/qioqiod` — Unified daemon composition root (`serve --mode unified|harness|gateway`, `info`)
- `target/release/qioqio-harness` — Unified CLI/TUI/headless agent (`chat`, `run`, `eval`, `auth`, `doctor`, `attach`, `daemon`, ...)
- `target/release/qioqio-desktop` — GPUI desktop workbench (`qioqio-desktop`)

### Subsystem Independence Checks
1. **Harness-Only Mode (Zero Gateway / Network Takeover)**:
   ```bash
   qioqiod serve --mode harness
   ```
   - Starts `MultiSessionManager` and writes `$QIOQIO_HOME/run/qioqiod-sessions.json` (`0600`, zero secrets).
   - Never starts HTTP/TLS proxy listeners or touches OS proxy settings.
2. **Gateway-Only Mode (Zero Agent Loop)**:
   ```bash
   qioqiod serve --mode gateway
   ```
   - Starts Gateway Control API (`127.0.0.1:18082`) with `0600` Bearer token file without initializing any Harness session.
3. **Unified Mode**:
   ```bash
   qioqiod serve --mode unified
   ```
   - Co-hosts both subsystems in one process with coordinated graceful shutdown on `Ctrl-C`.

---

## 2. Credential Migration & Safe Rollback (D12)

Legacy Harness users with `$QIOQIO_HOME/credentials.toml` migrate safely in one direction without data loss:

```bash
# 1. Inspect active authority (always secret-free)
qioqio-harness auth status [--json]

# 2. Preview migration (default --dry-run, zero writes)
qioqio-harness auth migrate-gateway --dry-run [--json]

# 3. Apply one-way import into Gateway providers.json + OS Keychain
#    (legacy credentials.toml is NEVER deleted or modified)
qioqio-harness auth migrate-gateway --apply [--json]

# 4. Emergency kill-switch rollback to legacy credentials.toml (zero data loss)
QIOQIO_GATEWAY_AUTH=0 qioqio-harness auth status
```

- Plaintext API keys and Gateway control tokens are never persisted into `desktop.toml`, `qioqiod-sessions.json`, `events.jsonl`, or CLI `stdout`/`stderr`.

---

## 3. Repository & Branch Rollback Anchors

All pre-v0.8 assets remain untouched and directly restorable:

| Anchor | Commit SHA | Purpose |
|---|---|---|
| `backup/h-main-971a2ec` | `971a2ec3163a0860ded77927331ea05e96db1ddd` | Clean `qioqio-harness` `main` prior to v0.8 integration |
| `backup/h-wip-stash-7ab761f` | `7ab761f7cdea509552dc5ca5727ad76e1b0feeda` | Full 144-file historical WIP + untracked tree `c39c2589` |
| `backup/g-main-bd4b617` | `bd4b617d366f9f251fb4a174d461ef7c98f0b357` | Original `qioqio` Gateway `origin/main` before subtree import |

Every integrated parallel task (`B1`–`B4`, `C1`–`C4`, `D1`–`D3`) landed via explicit merge or atomic feature commits and can be cleanly reverted individually without losing prior work.

---

## 4. Tauri Dashboard → GPUI Desktop Parity Matrix & M4 Removal Gate

> **M4 Design-First Requirement (Recorded 2026-12-05)**: Before formal M4 UI expansion, first define QioQio's visual direction, information architecture (IA), lightweight Design System, and shared GPUI component spec. Execute remaining Dashboard migration, real-data wiring, and visual polish as one unified design process, and **completely remove Tauri dependencies** (`gateway/app/src-tauri`) during M4 once platform verification passes.

| Legacy Tauri Dashboard Surface | GPUI Desktop Status (v0.8 Baseline) | Notes |
|---|---|---|
| Gateway Health & Runtime Status | **Wired (`D1`/`D3`)** | Live `GET /api/health` + `GET /api/status` (`RuntimeStatus`) in `SettingsTab::Gateway` & `DevPanel` |
| Provider CRUD (`providers.json`) | **Wired (`D1`)** | Live `GET/POST/DELETE /api/providers` in `SettingsTab::Models` |
| Usage & Request Monitor | **Wired (`D2`)** | Canonical `UsageReport` + `RequestsPage` in `SettingsTab::Models` & `DevPanel` (honest `unpriced` handling) |
| Routing & Policy Rules | **Wired (`D3`)** | Live `GET /api/rules` + `PATCH /api/rules/{id}` enable/disable toggle in `SettingsTab::Gateway` |
| Capability Approvals (Shared Approval Surface) | **Wired (`D3`)** | Live `GET /api/capabilities/approvals` + `POST .../decide` alongside Harness tool HITL |
| Live Harness Session Attach / Switch | **Wired (`D1`/`D2`/`D3`)** | `HarnessSessionBridge` IPC + startup auto-discovery (`qioqiod-sessions.json`) + Sidebar quick-attach |
| System Proxy Toggle / CA Install / Browser Pairing UI | **Wired (v0.8.0)** | System Proxy restore/re-apply/offline emergency restore + Local Root CA status/init/copy in `Settings -> Network & Service`; live `qioqiod` status + extension pairing approve/reject in `Integrations -> Browser Extension` |
| Legacy Tauri Shell (`gateway/app/src-tauri`) | **Removed (M4.3)** | Deleted cleanly after M4.3 parity & rollback anchor `backup/pre-tauri-removal-02ff4ba`; zero `tauri`/`wry`/`tao` dependencies remain |

---

## 5. Honest Verification Matrix (v0.8 RC)

### Verified on Linux Integration Host
- Unified 20-crate `cargo check --workspace --all-targets`: **PASS (0 errors)**
- Strict `cargo clippy --no-deps --all-targets -- -D warnings` on all unified Harness/Desktop/`qioqiod` crates: **PASS (0 errors)**
- Offline unit & E2E suites (`qioqio-core`, `qioqio-llm`, `qioqio-profiles`, `qioqio-adapters`, `qioqio-daemon`, `qioqiod`, `qioqio-desktop`, `qioqio-evals` 284/284; `qioqio-cli` lib 249/249, `e2e_doctor_unified` 3/3, `e2e_auth_gateway_live` 2/2, `e2e_delta_modes_swarm` 30/30, `headless_ui_core_tests` 11/11; Python ACP 13/13; Browser Extension `bun test` 8/8): **PASS**
- `evals/v08_regression_suite.json` (`2/2`, `Pass@1 = 1.0`, ordered trajectory checks) & `evals/core_regression_suite.json` (`7/7` tasks / `14/14` trials, `Pass@1 = 1.0`): **PASS**
- Real online native LLM streaming smoke (`qioqio-harness chat --print --output-format stream-json --provider anthropic --model glm-5.3-flash` via `open.bigmodel.cn`): **PASS** (live token-by-token `reasoning_delta` chunks + verified `final_result` `STREAM_OK`, 16 output tokens, exit 0, zero secret leakage)
- Real Linux Wayland GPUI live launch & screenshot pipeline (`qioqiod serve --mode unified --ephemeral-ports` + `qioqio-desktop` on `wayland-0` + `spectacle -b -n -a`): **PASS** (window rendered cleanly; 1 minor inline-code paragraph right-edge wrap clipping noted for M4 design pass)
- Real ACP live delegation (**5/5 verified 2026-12-06**): `claude-agent-acp` v0.113.0 (`haiku`, 5-turn persistent fail→same-session-retry→pass), `pi-acp` v0.0.35 (`glm-5.3`), `zcode-acp-server` (`GLM-5.3-Flash`, `HARNESS_ZCODE_OK`), `agy acp` (`antigravity-acp`, `HARNESS_AGY_OK`), and `codex-acp` (`HARNESS_CODEX_OK`): **PASS**
- Linux `qioqio-platform` native `/proc/net/tcp` + `/proc/<pid>/fd` socket-attribution parity (`qioqio-platform` 129/129): **PASS**

### Pending / Requires Target Environment Verification (Honest Disclosure)
- [ ] **macOS Real GUI Re-Verification**: Verify Stage 1 unified top `TitleBar` + centered traffic lights (no overlap with logo/sidebar), top-left drag, native App Menu Bar (`Cmd+Q/H/W/M/,`), and Dock reopen on macOS host.
- [ ] **macOS Real OS Keychain**: `SecurityCliKeychain` live read/write/migrate round-trip on macOS (Linux uses `FakeKeychain` / `QIOQIO_KEYCHAIN_FILE` opt-in).
- [x] **Real Online LLM Native Streaming Smoke**: Verified live (`glm-5.3-flash` via `stream-json`, 2026-12-05). Multi-endpoint live online failover smoke remains optional (already covered end-to-end against dual loopback SSE servers).
- [ ] **Real OS System Proxy Takeover & Rollback**: Host network proxy switch verification on macOS.
- [x] **Linux Host `qioqio-platform` Socket Attribution**: Resolved natively via `/proc/net/tcp` + `/proc/<pid>/fd` (`129/129 PASS`). Only the external DNS latency flake in `qioqio-gateway-daemon` (`stage08_network_watchdog_quic_pinning_upstream_and_attribution_end_to_end`) depends on host resolver speed.
