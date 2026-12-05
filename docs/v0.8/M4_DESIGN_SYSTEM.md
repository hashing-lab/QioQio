# QioQio M4 Unified Desktop — Visual Direction, IA, Design System & Tauri Removal Spec

Status: **DRAFT — Awaiting User Sign-Off (Design-First Gate before M4 Coding)**
Date: 2026-12-05 | Owner: Antigravity (Maintainer)

> Per project policy (2026-12-05): Tauri Dashboard migration, GPUI real-data wiring, visual refinement, and full Tauri dependency removal are executed as **one unified product design process** — no "migrate first, rewrite UI later".

---

## 1. Visual Direction ("Quiet Instrument Panel")

Unify the existing T3 Code GPUI Workbench (`crates/desktop/src/theme/t3_theme.rs`) and Gateway Control Panel (`gateway/app/DESIGN.md`) under a single visual language:

1. **Precision Dark-First, Native Light Parity**:
   - **Dark (Default)**: True `#000000` canvas & rail, `#111113` primary card surface, `#161619` elevated modal/drawer surface, `white/8%` (`rgba(255,255,255,0.08)`) hairline borders, `#3b63f6` action accent.
   - **Light**: `#ffffff` canvas, `#fafafa` rail/sidebar, `#f4f4f5` primary surface, `#e4e4e7` borders, `#3b63f6` accent.
2. **Calm When Healthy, Unmistakable When Degraded** (inherited from `gateway/app/DESIGN.md`):
   - Normal Gateway / Proxy / Upstream health compresses into **one compact 3-dot status pill** in the 48px top chrome (`GW · Proxy · Net`).
   - Only when a subsystem degrades, an unauthorized proxy change occurs, or a high-risk approval is pending does a **global top Anomaly / Action Banner** slide in with one-click recovery.
3. **Honest Telemetry & Zero Fabricated Numbers**:
   - Unknown pricing renders `unpriced` (never `$0.00`).
   - Unattributed network traffic renders `Unknown Source` (never guessed).
   - Unavailable platform features (e.g., per-process bypass under system proxy) render disabled with a concrete one-line reason and direct alternative link.
4. **Known Visual Defect Logged for Fix in M4 Phase 4.1**:
   - Observed in live Wayland screenshot (`qioqio_desktop_linux_live.png`): inline-code paragraphs inside `messages_timeline.rs` slightly clip at the right container boundary (`...diff viewport accordin`). Fix via proper `min_w_0()` + `flex_wrap()` / soft-wrap container constraints in the unified Markdown renderer.

---

## 2. Unified Information Architecture (IA)

Replace ad-hoc Gateway controls buried inside `SettingsModal` / `DevPanel` with **one coherent multi-surface workspace** inside the single `qioqio-desktop` window:

```text
+---------------------------------------------------------------------------------+
| 48px Unified TitleBar: [Mode Switcher]  Context Breadcrumb   [GW·Proxy·Net Pill] [⌘K] [Dock] |
+---------------------------------------------------------------------------------+
| [Global Anomaly / Pending Approval Banner — hidden when healthy]                |
+--------+------------------+------------------------------------+----------------+
| 48px   | 260px Context    | Primary Canvas (flex_1, min_w_0)   | Optional 360px |
| Icon   | Sidebar          |                                    | Right Dock     |
| Rail   |                  |                                    |                |
|        | (Mode-scoped)    |                                    |                |
| [Code] | • Live qioqiod   | • Chat Timeline + WorkLog +        | • Diff Panel   |
|        |   Sessions       |   Composer + Inline HITL Cards     | • Terminal     |
|        | • Projects &     |                                    | • Dev Panel    |
|        |   Threads        |                                    |   (dev flag)   |
|        |                  |                                    |                |
| [Net]  | • Control Center | • Agent Dock + Live Traffic Table  | • Agent/Rule/  |
|        | • Traffic & Cost | • Routing Rules (ordered + test)   |   Request      |
|        | • Routing Rules  | • Providers & Models (master/det.) |   Inspector    |
|        | • Providers      | • Agents / Endpoints / Bypass      |   Drawer       |
|        | • Agents/Access  | • Network Diagnostics & Recovery   |                |
|        | • Diagnostics    |                                    |                |
|        |                  |                                    |                |
| [Appr] | • Pending Queue  | • Shared Approval Center (D12):    | • Payload &    |
|        | • Recent History |   Harness Tool HITL + Gateway      |   Policy Trace |
|        |                  |   Capability Ask in one unified    |                |
|        |                  |   AllowOnce / Session / Deny queue |                |
|        |                  |                                    |                |
| [Cfg]  | • Appearance     | • General, Auth Migration Status,  |                |
|        | • Auth & Keys    |   Gateway Ports, Privacy/Logs,     |                |
|        | • Storage/TOML   |   Worktrees, Advanced (collapsed)  |                |
+--------+------------------+------------------------------------+----------------+
```

### Key IA Rules
- **No Dual Sidebar Clutter**: The 48px left Icon Rail switches primary workspace (`Code` / `Network` / `Approvals` / `Settings`). Each mode owns its 260px context sidebar cleanly.
- **Zero-Click Awareness Across Modes**:
  - `Approvals` rail icon shows an amber numeric badge whenever *either* Harness HITL or Gateway capability approvals are pending.
  - Top bar `GW · Proxy · Net` pill is always visible across all modes and jumps directly to `Network -> Diagnostics` on click.
  - `DevPanel` moves behind an explicit developer toggle (`Ctrl+Shift+D` / `dev_panel_open_on_start = false` by default for production users, kept enabled for dev presets).

---

## 3. Lightweight Design System Tokens (`crates/desktop/src/theme/tokens.rs`)

Keep the Design System intentionally small and strict — **no arbitrary one-off pixel values or raw hex colors in page views**:

### 3.1 Color Tokens (`QioQioPalette`, evolving `T3Palette`)
- **Surfaces**: `bg_canvas`, `bg_rail`, `bg_sidebar`, `bg_surface`, `bg_surface_elevated`, `bg_code`, `bg_row_hover`, `bg_row_active`
- **Borders**: `border_subtle` (dividers), `border` (cards/inputs), `border_focus` (active ring)
- **Typography**: `text_primary`, `text_secondary`, `text_muted`
- **Semantic Status**: `accent`/`accent_soft` (active/streaming), `success`/`success_soft` (healthy/verified), `warning`/`warning_soft` (approval/degraded), `danger`/`danger_soft` (error/high-risk/blocked), `purple`/`purple_soft` (thinking/plan)

### 3.2 Spacing & Radius Scale
| Token | Value | Use |
|---|---|---|
| `SPACE_XS` / `SM` / `MD` / `LG` / `XL` | `4 / 8 / 12 / 16 / 24 px` | Element gaps, card padding, section rhythm |
| `RADIUS_SM` / `MD` / `LG` / `PILL` | `4 / 6 / 10 / 999 px` | Inline badges, buttons/rows, cards/modals, pills |
| `CHROME_HEIGHT` | `48 px` | Unified TitleBar & sidebar top header |
| `RAIL_WIDTH` | `48 px` | Primary workspace Icon Rail |
| `INSPECTOR_WIDTH` | `360 px` | Right detail/diff/inspector dock |

### 3.3 Typography Scale
| Role | Size | Weight | Font |
|---|---|---|---|
| `PageTitle` | `15 px` | Semibold | UI Sans |
| `SectionHeading` | `12 px` | Semibold (uppercase muted `10.5 px` for micro-labels) | UI Sans |
| `Body` | `13 px` | Regular | UI Sans |
| `Meta / Caption` | `11 px` | Regular / Medium | UI Sans |
| `Code / Telemetry` | `12 px` | Regular (tabular alignment for ports/tokens/ms) | Monospace |

---

## 4. Shared GPUI Component Specification (`crates/desktop/src/ui/kit/`)

All migrated Gateway views AND refreshed Code views MUST compose from these 8 shared primitives (built on `gpui-kit 0.11.0`, zero inline ad-hoc card/badge duplication):

1. **`SurfaceCard`**: Standard bordered card (`bg_surface`, `border`, `RADIUS_LG`, `SPACE_MD` padding) with optional header row (`title`, `subtitle`, `trailing actions`).
2. **`StatusBadge` & `HealthTripletPill`**:
   - `StatusBadge(Tone::{Neutral, Accent, Success, Warning, Danger}, label)`
   - `HealthTripletPill`: The 3-independent-dot `GW · Proxy · Net` pill (never collapses 3 independent failure modes into 1 green dot).
3. **`AnomalyBanner`**: Global full-width warning/danger strip with message + primary recovery CTA + dismiss/details link.
4. **`ListRow`**: Unified clickable/hoverable row (`bg_row_hover` / `bg_row_active`, leading icon/dot, title + subtitle with `.min_w_0().truncate()`, trailing status + action slot).
5. **`KeyValueGrid`**: Clean 2-column metadata grid for Inspector drawers (ports, PID, protocol, model, latency, token counts).
6. **`FilterBar`**: Compact search + segmented filter pills (`All`, `Modified`, `Errors`, etc.) for Traffic, Rules, and Threads.
7. **`ApprovalActionCard`**: Shared D12 approval card rendering both Harness tool HITL (`PendingHitl`) and Gateway capability asks (`GatewayCapabilityApproval`) with unified `Allow Once` / `Allow Session` / `Deny` actions and explicit risk/side-effect callout.
8. **`EmptyState`**: Consistent centered icon + explanation + primary CTA when a list (sessions, providers, rules, approvals) is empty or `qioqiod` is not running.

---

## 5. Legacy Tauri Dashboard Migration & Complete Tauri Removal Plan

### 5.1 Page-by-Page Disposition (`gateway/app/src/pages/` -> `crates/desktop/`)

| Legacy Tauri Page | Disposition in M4 GPUI | Live Backend API (Already Exists in `qioqiod`) |
|---|---|---|
| `Home.tsx` (Control Center + Agent Dock + Recent Requests) | **Migrate → `Network -> Control Center`** | `GET /api/status`, `/api/discovery`, `/api/requests?limit=12`, `/api/rules` |
| `Traffic.tsx` (Requests + Usage) | **Migrate → `Network -> Traffic & Cost`** | `GET /api/requests`, `/api/requests/{id}`, `/api/usage` |
| `Routing.tsx` (Ordered Rules + Dry-Run) | **Migrate → `Network -> Routing Rules`** | `GET/POST/PATCH/DELETE /api/rules`, `POST /api/rules/reorder`, `/api/rules/dry-run` |
| `Providers.tsx` (Providers + Models + Keychain status) | **Migrate → `Network -> Providers`** | `GET/POST/PATCH/DELETE /api/providers`, `PUT/DELETE /api/providers/{id}/key`, `POST .../test`, `/api/models` |
| `Agents.tsx` (Agents / Unknown / Endpoints / Bypass) | **Migrate → `Network -> Agents & Access`** | `/api/discovery`, `/api/agents/unknown`, `/api/endpoints`, `/api/bypass` |
| `Capabilities.tsx` (Tools / Skills / Approvals) | **Split → `Approvals` (shared queue) + `Network -> Capabilities`** | `/api/capabilities/snapshot`, `/api/capabilities/approvals`, `/api/capabilities/approvals/{id}/decide` |
| `Diagnostics.tsx` (Health / Proxy Diff / Checks / Recovery) | **Migrate → `Network -> Diagnostics`** | `GET /api/status`, `/api/diagnostics/checks`, `/api/diagnostics/events`, `/api/ingress` |
| `Settings.tsx` | **Merge → Unified `Settings` mode** | `GET/PATCH /api/settings`, `DesktopConfig`, `auth status` |
| `DesignNotes.tsx` | **Retire** (superseded by this spec) | — |

### 5.2 Complete Tauri Dependency Removal (M4 Phase 4.2 Exit Gate)

Once every row marked **Migrate** above is live-wired in GPUI, verified via automated Wayland screenshot pipeline (`scripts/ui_screenshot_suite.sh` capturing all 4 modes + dark/light themes), and verified on macOS:

1. **Remove Legacy Tauri Crate & Web Frontend**:
   - Remove `gateway/app/src-tauri/` (`tauri = "2"`, `tauri-build = "2"`, `tauri-plugin-log = "2"`).
   - Remove `gateway/app/` React/Vite/Tauri shell (preserving `gateway/extension/` MV3 browser extension untouched!).
2. **Clean Workspace & Packaging**:
   - Remove `gateway/app/src-tauri` from root `Cargo.toml` `exclude` list.
   - Update `gateway/packaging/` build scripts (`build-app.sh`, `build-release.sh`, `dev-app.sh`) to bundle `qioqio-desktop` + `qioqiod` + `qioqio-harness` directly with zero Tauri/WebView dependencies.
3. **Verification Gate for Tauri Removal**:
   - `rg -n "tauri" Cargo.toml crates/ gateway/crates/ .github/` returns **zero active build/runtime dependencies** (historical docs/CHANGELOG references excluded).
   - Full `cargo check --workspace --all-targets`, `cargo clippy`, `cargo test`, and automated GPUI multi-screen screenshot checks pass 100%.

---

## 6. Execution Phases & Multi-Agent Parallel Split (After Sign-Off)

| Phase | Scope | Owner(s) |
|---|---|---|
| **M4.0 (This Doc)** | Visual Direction, IA, Design System, Component Spec & Tauri Removal Plan | Antigravity → **User Sign-Off** |
| **M4.1 Foundation** | `theme/tokens.rs` + `ui/kit/` 8 shared primitives + 48px Icon Rail + Global `HealthTripletPill` & `AnomalyBanner` + Markdown wrap fix + automated Wayland screenshot script | Antigravity (Mainline) |
| **M4.2 Network Views** | Migrate Control Center, Traffic & Cost, Routing Rules, Providers, Agents/Access, Diagnostics onto `ui/kit/` + live `qioqiod` APIs | Parallelizable across Antigravity / Codex / ZCode (clean per-page file ownership) |
| **M4.3 Shared Approvals & Tauri Removal** | Unified `Approvals` mode (Harness HITL + Gateway Ask), packaging update, delete `gateway/app/` + `src-tauri`, zero-Tauri CI gate + full multi-screen Wayland & macOS verification | Antigravity (Maintainer) |
