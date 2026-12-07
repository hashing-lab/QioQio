# QioQio M4.0 Unified Desktop Design Specification (Rev 2)

Status: **REVISED FOR DESIGN REVIEW — No large-scale production UI coding until approved**
Date: 2026-12-05 | Maintainer: Antigravity | Runtime Baseline: `gpui-kit = "=0.11.0"` (unchanged)

---

## 1. Product Positioning & Revised Information Architecture (IA)

QioQio's product identity is an **All-in-One AI Workspace**, NOT a network control panel with an attached coding chat. Features are organized by **user intent**, never by whether the backing API lives in Harness or Gateway.

### 1.1 Single Primary Navigation (Left Icon Rail Only — Zero Duplicate TitleBar Switcher)

The collapsible Left Icon Rail (default `48px`, hideable) is the **sole primary switcher**, containing **4 calm top-level destinations**:

| # | Primary Mode | Sub-Navigation (Context Sidebar, resizable default `260px`) | Product Scope & Future Extension Hooks |
|---|---|---|---|
| 1 | **Workspace** | • **Live `qioqiod` Sessions** (auto-discovered)<br>• **Projects & Threads** (Workbench / Tree)<br>• *(Future IA slot: General AI Chat, Super Goals — reserved structurally, NOT built in M4)* | Primary Agent Coding Workbench: Chat Timeline, Composer, Tool Calls, WorkLog, inline HITL approvals, Diff Panel, Embedded Terminal |
| 2 | **Resources** | • **Providers & Accounts** (Gateway registry, Keychain status, Coding Plans / Subscriptions)<br>• **Models & Routing** (Model Catalog, Aliases, Ordered Routing Rules + Dry-Run)<br>• **Usage & Cost** (Token/Request analytics, honest `unpriced` reporting, Request Log) | All model supply, credentials, routing policies, and cost/traffic observability — unified regardless of Harness vs Gateway backend |
| 3 | **Integrations** | • **External Agents** (Detected apps/CLIs, Agent Dock / Policy, Unknown Sources)<br>• **Skills & MCP** (Local/Gateway skills, External MCP servers, Capability governance)<br>• **Browser Extension** (Pairing status, tab bridge, workspace disclosure boundary)<br>• **Endpoints & Bypass** (LLM Endpoint whitelist, Domain bypass list) | Everything connecting QioQio to external tools, agents, and browsers |
| 4 | **Settings** | • **General & Appearance** (QioQio Midnight / Cream, density, layout reset)<br>• **Security & Approvals** (Unified Auth authority/migration + **Full Approvals History**)<br>• **System Service** (`qioqiod` mode, launchd/systemd status, restart, close-to-tray behavior)<br>• **Network & Diagnostics** (Optional System Proxy takeover, CA status, 7-point health checks, proxy snapshot diff & guarded recovery)<br>• **Advanced & Storage** (Collapsed by default: ports, TOML, SQLite cache stats, Dev Panel toggle) | System-level configuration, safety controls, optional network takeover, and diagnostics |

### 1.2 Independent Judgment on Approvals & TitleBar Layout

- **Why Approvals is NOT a 5th Top-Level Rail Item**:
  Approvals are interrupt-driven actionable tasks, not a static browsing destination. Giving Approvals a permanent rail slot either sits empty 95% of the time or pulls users out of their active session. Instead, we use a **3-point approval pattern**:
  1. **In-Session Inline Approval Card**: Harness tool HITL renders directly inside the active Workspace thread timeline where context lives.
  2. **Global Pending Approvals Trigger (TitleBar)**: A compact amber pill (`N Pending`) appears in the TitleBar whenever *either* Harness HITL or Gateway capability approvals are pending, opening a non-destructive right **Approvals Sheet** (`gpui_kit::component::sheet::Sheet`) without losing the current screen.
  3. **Full Approvals History Page**: Permanently reachable under `Settings -> Security & Approvals` (and via `"View History →"` at the bottom of the Approvals Sheet).
- **Zero Duplicate Navigation in TitleBar (`44px–48px`)**:
  - **Left**: Brand mark (only when Rail collapsed) + Context Breadcrumb (`Workspace / Project / Thread`, or `Resources / Providers`). **No Mode Switcher tabs in TitleBar.**
  - **Right**: `[Pending Approvals Pill (only when >0)]` · `[Compact Health Triplet Pill]` · `[⌘K Command Palette]` · `[Right Dock / Terminal Toggles]`.

---

## 2. Brand Identity & Visual Direction — "Warm Native Tech"

Anchored directly to the existing **QioQio Cat-Q Logo** (`gateway/app/src-tauri/icons/icon.png`), shifting away from stark `#000000` OLED black + generic high-saturation `#3b63f6` tech blue toward a **warm, restrained, native-grade workbench** (referencing Zed's native crispness, Linear's visual consistency, Raycast's tactile interaction detail, and Bear's restrained warmth).

### 2.1 Logo & Asset Governance
- **Preserve the official Cat-Q logo untouched** — never redraw or stylize it into cartoon/mascot illustrations.
- **Asset migration in M4.3** (`gateway/app/src-tauri/icons/` → `crates/desktop/assets/`):
  - App Icons: `icon.png`, `icon.icns`, `icon.ico`, `32x32.png`, `128x128.png`, `128x128@2x.png`
  - Monochrome Tray Templates: `tray-template.svg`, `tray-template.png`, `tray/{idle,sleep,alert}.png` + animation frames
- **Restraint Rule**: Brand Mocha (`#7D5C51`/`#B39583`) and Brand Peach (`#F1B1A4`/`#EAB0A3`) are strictly micro-accents (onboarding welcome mark, subtle highlight dots, brand badges). **Never** flood work surfaces with pink/brown or use Peach for errors.

### 2.2 Visual Direction Comparison (Before vs M4 Warm Native Tech)

| Dimension | Legacy v0.7/D1–D3 (T3 Code Clone) | M4 Revised (**Warm Native Tech**) |
|---|---|---|
| Dark Canvas / Surface | Pure `#000000` / `#111113` (harsh cold contrast) | **QioQio Midnight**: `#15181D` / `#20242B` (ink-charcoal with warm ivory text `#F3ECE3`) |
| Light Canvas / Surface | Generic `#FFFFFF` / `#F4F4F5` (cool zinc) | **QioQio Cream**: `#FAF7F2` / `#FFFCF8` (warm paper cream with ink text `#22252C`) |
| Primary Interactive Accent | Generic `#3B63F6` neon blue | Logo **Qio Cat-Eye Blue**: `#78B4E5` (Midnight, `OnAccent #141A20`) / `#326DA0` (Cream, `OnAccent #FFFFFF`) |
| Theme Engine | Parallel `T3Palette` struct duplicating colors | **Native `gpui-kit 0.11.0` `ThemeColor`** as primary authority + minimal `QioQioBrandExt` (8 tokens) |
| Navigation | Gateway buried in `SettingsModal` & `DevPanel` | Unified 4-mode AI Workspace (`Workspace` / `Resources` / `Integrations` / `Settings`) |

### 2.3 QioQio Signature Themes (Mapped Directly onto `gpui-kit 0.11.0` `ThemeColor`)

All primary text/surface pairings verified to exceed **WCAG AA (≥4.5:1)**, with primary copy at **AAA (≥14:1)**:

| Semantic Role | `gpui-kit` `ThemeColor` Field | **QioQio Midnight** (Default Dark) | **QioQio Cream** (Light) | Contrast Check |
|---|---|---|---|---|
| Canvas | `background` | `#15181D` | `#FAF7F2` | Base |
| Sidebar / Rail | `sidebar`, `title_bar` | `#191C21` | `#F1ECE5` | Base |
| Card / Surface | `group_box`, `secondary`, `list` | `#20242B` | `#FFFCF8` | Elevated |
| Elevated Popover | `popover` | `#292E36` | `#FFFFFF` | Floating |
| Hover / Active Row | `list_hover`, `accent` | `#252A31` | `#EAE5DD` | Subtle lift |
| Primary Border | `border`, `input`, `sidebar_border` | `#3D424B` | `#DCD3C9` | Clear hairline |
| Primary Text | `foreground`, `sidebar_foreground` | `#F3ECE3` | `#22252C` | ~15.1:1 / ~14.4:1 (AAA) |
| Muted Text | `muted_foreground` | `#969BA3` | `#62666C` | ~5.6:1 / ~5.6:1 (AA+) |
| Primary Accent | `primary`, `button_primary`, `ring` | `#78B4E5` | `#326DA0` | ~8.3:1 / ~5.4:1 (AA+/AAA) |
| On Primary Accent | `primary_foreground`, `button_primary_foreground` | `#141A20` | `#FFFFFF` | Paired above |
| **Semantic: Success** | `success` | `#4ADE80` | `#15803D` | Independent of brand |
| **Semantic: Warning** | `warning` | `#FBBF24` | `#B45309` | Independent of brand |
| **Semantic: Danger** | `danger` | `#F87171` | `#DC2626` | Clearly distinct from Peach |
| **Semantic: Info** | `info` | `#78B4E5` | `#326DA0` | Aligns with Qio Blue |

**Minimal Product-Only Extension (`QioQioBrandExt`, 10 fields only — no parallel theme engine)**:
- `code_bg`: `#111419` (Midnight) / `#F0EBE4` (Cream)
- `subtle_border`: `#2B3037` / `#E9E2D9`
- `secondary_text`: `#BFC1C6` / `#545B65` (~8.6:1 / ~6.7:1)
- `accent_soft`: `#263748` / `#E3EDF5`
- `brand_peach`: `#EAB0A3` / `#F1B1A4` *(brand micro-accent only, NEVER danger/error)*
- `brand_mocha`: `#B39583` / `#805D50` *(brand micro-accent only)*
- `thinking`: `#C084FC` / `#7E22CE` (independent reasoning state)
- `streaming`: `#78B4E5` / `#326DA0` (active token stream)
- `diff_add_bg/fg`, `diff_del_bg/fg`: tuned softly to Midnight & Cream surfaces.

---

## 3. Primary Workbench Experience & Responsive Layout

### 3.1 Flexible, Resizable, Persistent Layout (Using `gpui-kit::component::resizable`)
- **Candidate Defaults (NOT locked constants)**:
  - Left Rail: `48px` (collapsible via `Ctrl+Shift+R`)
  - Context Sidebar: `260px` default, draggable `200px–380px`, collapsible (`Ctrl+B`)
  - Right Dock / Inspector: `360px` default (`420px` for Diff), draggable `280px–640px`, collapsible
  - Bottom Terminal Drawer: `220px` default, draggable `140px–480px`, collapsible (`Ctrl+J`)
- **Minimum Main Canvas Guarantee**: Primary workspace canvas enforces `min_w(px(480.0))`. Below `1120px` window width, Right Inspector automatically converts to a non-blocking overlay `Sheet` so Chat/Tables never crush.
- **Persistence**: Widths, collapsed states, active theme (`Midnight`/`Cream`), density, and terminal height persist cleanly to `DesktopConfig` (`desktop.toml`).

### 3.2 Agent Coding Workbench Priorities (Not Just Gateway Migration)
1. **Chat Timeline & Long-Session Scrolling**:
   - Use `gpui_kit::component::virtual_list` / `message_scroller` for smooth 1000+ item long-session scrolling without frame drops, with sticky "Jump to Latest" button when scrolled up.
   - **Fix Inline-Code / CJK Wrapping Defect**: Replace unrestrained horizontal flex spans in `messages_timeline.rs` with `TextView::markdown` or properly wrapped `min_w_0()` text blocks so Chinese/English mixed paragraphs with inline code never clip at the right edge (verified via Wayland screenshot!).
2. **Streaming Output & Reasoning**:
   - Live `Thinking` accordion (collapsible, violet `thinking` indicator, elapsed timer) + live `Streaming` markdown body (cat-eye blue pulse dot) with zero duplicate commit when finalized.
3. **Tool Call & WorkLog**:
   - Compact collapsible step rows (`Read`, `Search`, `Edit +18 -5`, `Bash` duration ms) with expandable output drawer and direct `"Open in Diff"` / `"Open in Terminal"` links.
4. **Composer**:
   - Multi-line CJK/grapheme-safe input with `@file` / `$skill` / `/command` popups, context chips, model/effort/work-mode selectors, queued follow-up pill strip while streaming, and instant `Cancel` button.
5. **Diff & Embedded Terminal**:
   - Reuse `gpui_kit::component::diff` / existing unified/split diff scoped by turn checkpoints; keep real `alacritty_terminal` drawer synced to QioQio Midnight/Cream ANSI palettes.

---

## 4. `gpui-kit 0.11.0` Reuse Inventory vs Necessary Product Extensions

Verified directly against `gpui-kit 0.11.0` (`gpui-component 0.11.0`) in the workspace Cargo registry — **zero dependency upgrades, zero parallel widget rewrites**:

| Need | Reuse Directly from `gpui-kit 0.11.0` | Thin Product Wrapper Needed? |
|---|---|---|
| Theme & Dark/Light Mode | `component::theme::{Theme, ThemeColor, ThemeMode, ActiveTheme}` | **Only** `apply_qioqio_theme()` + 10-field `QioQioBrandExt` |
| Resizable Split Panes | `component::resizable::{h_resizable, v_resizable, ResizablePanel, ResizableState}` | None (persist widths to `DesktopConfig`) |
| Cards / Sections | `component::group_box::{GroupBox, GroupBoxVariants}` | None |
| Global Banners / Alerts | `component::alert::{Alert, AlertVariant}` (`.banner()`) | Thin `HealthBanner` binding 7-state model |
| Badges / Status Tags | `component::tag::{Tag, TagVariant}`, `component::badge::Badge` | Thin `HealthTripletPill` (3 independent status dots) |
| Tabs / Segmented Controls | `component::tab::{TabBar, Tab, TabVariant}` | None |
| Tables & Virtual Lists | `component::table::Table`, `component::list::List`, `component::virtual_list` | None |
| Key-Value Metadata | `component::description_list::{DescriptionList, DescriptionItem}` | None |
| Drawers / Modals / Palette | `component::sheet::Sheet`, `component::dialog::Dialog`, `component::command::Command` | None |
| Forms & Settings | `component::form`, `component::setting`, `component::input`, `component::switch`, `component::select`, `component::button` | None |
| Empty / Loading States | `component::empty::Empty`, `component::skeleton`, `component::spinner::Spinner` | None |
| Markdown / Code / Diff | `component::text::TextView`, `component::diff`, `component::highlighter` | Domain renderer for `WorkLog` & `ApprovalCard` |
| **Product-Specific Only** | — | 1) `HealthTripletPill` (7-state semantics)<br>2) `UnifiedApprovalCard` (distinct Harness vs Gateway badges/scope/TTL)<br>3) `AgentWorkLogCard` (Harness step + diff jump)<br>4) `BrandMark` (official unredrawn Cat-Q PNG) |

---

## 5. Health State & Unified Approval Semantics

### 5.1 Seven-State Health Model (Never Collapse Optional/Off Into Fault!)

Every subsystem (`Gateway`, `System Proxy`, `Upstream Network`, `qioqiod Harness`) reports one of **7 explicit states**:

| State | Visual Indicator | Triggers Global Banner? | Meaning |
|---|---|---|---|
| `Healthy` | Green dot (`success`) | Never | Running and verified |
| `OffByUser` | Neutral hollow dot (`muted`) | Never | User explicitly paused/stopped (e.g. proxy off) |
| `NotEnabled` | Neutral dim dot (`muted`) | **Never** | Optional feature not enabled (e.g. Harness-only mode without system proxy) |
| `Initializing` | Blue spinner/pulse (`info`) | Never | Starting up / binding ports / loading |
| `Degraded` | Amber dot (`warning`) | Only if actionable | Partial failure (e.g. one upstream failing, proxy tampered externally) |
| `Fault` | Red dot (`danger`) | **Yes** | Process crashed, port conflict, or proxy broken |
| `Unknown` | Gray `?` dot (`muted`) | Only if `qioqiod` expected | Daemon unreachable / telemetry stale |

- **Guarded One-Click Recovery**: Recovery actions in banners/Diagnostics strictly respect existing snapshot diff preview + confirmation + rollback safety (`inspect_local_proxy_recovery` / `emergency_restore_proxy_local` when daemon is down).

### 5.2 Unified Approval Display — Preserving Distinct Execution Semantics

Both Harness and Gateway approvals share **one visual card layout** (`UnifiedApprovalCard`) and appear in the **same global Pending Queue**, while explicitly preserving their different trust/lifetime contracts (never flattened into one fake permission model):

| Attribute | Harness Tool HITL (`PendingHitl`) | Gateway Capability Ask (`GatewayCapabilityApproval`) |
|---|---|---|
| Origin Badge | `Harness · Tool` (Qio Blue) | `Gateway · Capability` (Brand Mocha) |
| Scope & Target | Session ID, tool name, command/path diff preview, high-risk reason | Capability kind/name, agent/site domain, side-effects hint, immutable capability version + revision |
| Valid Decisions | `Allow Once`, `Allow Session` (where policy permits), `Deny` | `Allow Once`, `Allow Session`, `Allow Persist`, `Deny Once`, `Deny Persist` |
| Timeout / Fail-Closed | Blocks active agent turn until decided or cancelled | Server-enforced expiry (`expires_at`); fails closed if expired/cancelled/policy-revoked |

---

## 6. Comprehensive Tauri Migration & Removal Acceptance Matrix (M4.3 Gate)

### 6.1 UI Page & Split/Merge Completeness

| Legacy Tauri Page (`gateway/app/src/pages/`) | Disposition | Target in GPUI Desktop | Functional Verification Criteria (Not Screenshot-Only) |
|---|---|---|---|
| `Home.tsx` | **Split** | `Integrations -> External Agents` (Agent Dock) + `Resources -> Usage & Cost` (Recent Requests) + TitleBar `HealthTripletPill` | Live `GET /api/discovery`, `/api/status`, `/api/requests`, quick policy override → `Saved -> Verified` loop |
| `Traffic.tsx` | **Migrate** | `Resources -> Usage & Cost` (Requests Table + Detail Drawer + Usage) | Filter/search/detail fetch (`GET /api/requests`, `/api/requests/{id}`, `/api/usage`), honest `unpriced` |
| `Routing.tsx` | **Migrate** | `Resources -> Models & Routing` | Create/edit/enable/disable/reorder/delete rules + live `POST /api/rules/dry-run` |
| `Providers.tsx` | **Migrate** | `Resources -> Providers & Accounts` | CRUD providers, write/delete Keychain key (never echo plaintext), `POST .../test`, model catalog & subscriptions |
| `Agents.tsx` | **Migrate** | `Integrations -> External Agents` & `Endpoints & Bypass` | Agent profiles, unknown-agent convert/ignore, Endpoint whitelist CRUD, Bypass list CRUD |
| `Capabilities.tsx` | **Split** | `Integrations -> Skills & MCP` + Global Approvals Sheet / `Settings -> Security & Approvals` | Capability scan/toggle, MCP connect/disconnect, live approval decide (`allow_once`/`deny_once`) |
| `Diagnostics.tsx` | **Merge** | `Settings -> Network & Diagnostics` | Live 7-point `POST /api/diagnostics/checks`, proxy current-vs-backup diff, guarded restore |
| `Settings.tsx` | **Merge** | `Settings -> General / System Service / Advanced` | `GET/PATCH /api/settings`, `closeBehavior`, ports, privacy/storage clear, `auth status` & migration |
| `DesignNotes.tsx` | **Retire** | Superseded by `docs/v0.8/M4_DESIGN_SYSTEM.md` | N/A |

### 6.2 Non-Page Tauri Responsibilities (`gateway/app/src-tauri/src/` & `gateway/packaging/`)

Every non-UI duty previously owned by `qioqio-app` MUST be cleanly owned before deleting `src-tauri`:

| Non-Page Responsibility | Legacy Tauri Owner | M4.3 Unified Native Owner & Verification |
|---|---|---|
| Single-instance lock (`fs2`) | `src-tauri/src/instance.rs` | Port cleanly into `crates/desktop/src/infra/instance.rs` (same lock file semantics; unit-tested) |
| Daemon token & bridge discovery | `refresh_bridge` in `src-tauri/src/lib.rs` | Already in `DesktopConfig::resolve_gateway_endpoint()` + `qioqiod-sessions.json` auto-discovery; extend to read daemon `settings.json` read-only |
| Window `closeBehavior` (`hide` vs `quit`) | `src-tauri/src/lib.rs` | Handle GPUI window close request honoring `closeBehavior`; closing UI never kills `qioqiod` |
| System tray / menu bar (`tray-icon`) | `src-tauri/src/tray_animator.rs` | Move `tray_animator` + `tray-icon` integration into `crates/desktop/src/infra/tray.rs` (feature-gated/platform-safe; reuses official `tray-template.png` & frames in `crates/desktop/assets/`) |
| Offline emergency proxy recovery | `inspect_local_proxy_recovery`, `emergency_restore_proxy_local` | Direct Rust call from `crates/desktop` to `qioqio-platform` (works even when `qioqiod` is dead; tested against `FakeSystemProxyBackend`) |
| Native file / folder pickers | `pick_agent_path`, `pick_workspace_directory` | Native GPUI `cx.prompt_for_paths(...)` (already built into GPUI!) |
| Daemon service restart (`launchctl`/`systemctl`) | `restart_daemon` | Move helper to `crates/desktop/src/infra/service.rs` (platform-guarded; tested dry-run) |
| Browser extension OAuth / pairing handoff | `take_pending_extension_login` + `/api/extension/pair/*` | Wire pairing UI in `Integrations -> Browser Extension` against `qioqiod` Control API; `gateway/extension` `bun test` stays 100% green |
| Brand & tray icon assets | `gateway/app/src-tauri/icons/` | Relocate intact into `crates/desktop/assets/icons/` before deleting `src-tauri` |
| Build, install, upgrade & uninstall scripts | `gateway/packaging/*.sh`, `launchd/` | Update `build-app.sh` / `build-release.sh` / `dev-app.sh` / `verify-bundle.sh` to package `qioqio-desktop` + `qioqiod` + `qioqio-harness` |

### 6.3 M4.3 Hard Removal & Rollback Gates
1. **Explicit Pre-Removal Rollback Anchor**: Tag/branch `backup/pre-tauri-removal-<sha>` before deleting `gateway/app/`.
2. **Real Dependency Tree & Artifact Verification** (not just string grep):
   - `cargo tree --workspace` contains **zero** `tauri`, `tauri-build`, `tauri-runtime`, `wry`, or `tao` nodes.
   - Root `Cargo.toml` removes `gateway/app/src-tauri` from `exclude`.
   - Built release binaries (`qioqio-desktop`, `qioqiod`, `qioqio-harness`) and packaging bundles contain zero WebView/Tauri runtime artifacts.
3. **Browser Extension Integrity Gate**: `(cd gateway/extension && bun test)` passes 100% unchanged.
4. **Functional + Visual Acceptance**: All automated Rust/E2E/eval suites pass AND multi-screen GPUI screenshot verification passes across Midnight & Cream.

---

## 7. Continuous Visual Feedback Loop (Daily Development Standard)

Real GPUI screenshot capture is built into **daily M4 development**, not left to the end:

1. **Automated Capture Harness (`scripts/ui_visual_check.sh`)**:
   - Boots isolated `qioqiod` (`--ephemeral-ports --insecure-test-keychain`) + `qioqio-desktop` on Linux KWin Wayland (`wayland-0`), drives deterministic preview/fixture states, and captures PNGs via `spectacle -b -n -a -o`.
2. **Required Visual Coverage Matrix**:
   - **Themes**: `QioQio Midnight` AND `QioQio Cream`
   - **Window Sizes**: `1440×900` (standard desktop) AND `1080×720` (compact / inspector-as-sheet breakpoint)
   - **Content & Edge States**: Chinese/English long text & inline code wrapping, live streaming/thinking, WorkLog + Tool Calls, Diff + Terminal, empty state, loading state, disconnected daemon (`Unknown`/`NotEnabled`), error/degraded anomaly banner, and active Harness + Gateway approval cards.
3. **Independent Visual Review Loop**: After every M4 UI milestone, inspect rendered PNGs directly, log defects (clipping, contrast, spacing, alignment), fix them, and re-capture before merging.

---

## 8. Finalized Anti-AI UI Principles (User-Approved M4.0 Review)

QioQio Desktop MUST feel like a mature native desktop tool (Zed / Linear / Raycast / legacy T3 Code), never an AI-generated Web Admin Dashboard:

1. **Core Heuristics**:
   - **Flat by default**: Use surface contrast and hairline dividers (`1px` subtle borders) instead of stacked bordered boxes (`GroupBox` / card-inside-card).
   - **Text before badge**: Plain text, icons, and typographic hierarchy always win over rounded pills/tags. Never wrap file paths, model names, Git branches, worktree names, active session counts, `Keychain`, `unpriced`, or execution states in pills.
   - **Space before border**: Prefer generous whitespace (`16px–24px` section rhythm, `12px–14px` row padding) over boxing every group.
   - **Native before dashboard**: Keep the mature legacy T3 Code Workspace (`sidebar.rs`, `messages_timeline.rs`, `composer.rs`, `diff_panel.rs`, `terminal_drawer.rs`) intact; combine **Legacy mature Workspace UX + QioQio Midnight/Cream Themes + Unified 4-Mode IA**.
   - **Neutral by default**: Ordinary metadata stays neutral; color is reserved for true accent focus (`#78B4E5` / `#326DA0`) and genuine warnings/errors.
2. **Concrete Component Boundaries**:
   - **Left Rail (48px)**: Official unredrawn Cat-Q logo aligned to the 48px TitleBar hairline, `Workspace` / `Resources` / `Integrations` at top, **`Settings` pinned at bottom**. Zero duplicate `Settings` gear in Sidebar footer; zero duplicate mode tabs in TitleBar.
   - **TitleBar (48px)**: Breadcrumb (`Project / Thread` or `Mode / Subpage`) on left (responsive truncation so platform `- □ ×` window buttons never clip even at `1080×720`); compact flat `• GW  ○ Proxy` status dots + plain `Bell + count` approvals trigger on right.
   - **Approvals Drawer & Buttons**: Flat hairline-separated list; distinct `Harness · Tool HITL` vs `Gateway · Capability` semantics; standard desktop buttons (`Allow Once` / `Allow Session` / `Deny`); `Deny` uses soft restrained danger styling, never loud saturated solid crimson.
   - **7-State Health**: Optional System Proxy `Disabled` / `NotEnabled` renders as neutral hollow indicator (never yellow/red fault); never duplicate status banners across TitleBar and page bodies.

---

## 9. M4.1–M4.3 Execution Plan

| Phase | Core Deliverables | Parallelism & Exit Gate |
|---|---|---|
| **M4.0 (Approved)** | Revised Design Spec + Anti-AI UI Principles + Native GPUI Theme Preview | **Done**: User approved 4-mode IA, Midnight/Cream themes & Anti-AI UI rules |
| **M4.1 (Completed)** | • Native `gpui-kit 0.11.0` `ThemeColor` (`QioQio Midnight` & `QioQio Cream`) + official unredrawn Cat-Q assets (`crates/desktop/assets/icons/`)<br>• 48px Left Rail (`Workspace`/`Resources`/`Integrations` + bottom `Settings`), flat TitleBar, global non-blocking Approvals Drawer, flat `Resources`/`Integrations`/`Settings` shells wired to live `qioqiod`<br>• Fixed inline-code/CJK wrapping in `messages_timeline.rs`, fixed GPUI `AppState` re-entrancy panic on live Gateway/stream calls, fixed `1080×720` TitleBar truncation<br>• Verified via 5 real Wayland GPU screenshots (Midnight & Cream, `1440×900` & `1080×720`) | Maintainer mainline; exit verified with Midnight & Cream Wayland screenshots + strict clippy + `cargo test` |
| **M4.2 (Completed)** | • Locked M4.1 visual baseline (`docs/v0.8/visual_baseline/`) + `skills/qioqio-desktop-ui/SKILL.md`<br>• Productized **Resources** (Master-Detail Provider Inspector, Keychain read/write/clear, Test Connection, Discover Models, generic `+ Add Provider`, Route Dry-Run, Usage & Request Detail)<br>• Productized **Integrations** (External Agents, Skills & MCP, Browser Extension pairing, Endpoints & Bypass)<br>• Productized **Settings** (Follow System/Cream/Midnight auto-save, Security & Approvals History, Network & Service, Diagnostics & Advanced) + Safe-default-first High-Risk Approvals | Verified via live `qioqiod` E2E tests (`02ff4ba`) + 6 Wayland Cream/Midnight screenshots |
| **M4.3 (Completed)** | • Ported non-page duties (`infra/instance.rs` single-instance `0600` flock + `app.sock` wakeup + `qioqio://` parser; `infra/service.rs` daemon discovery/restart + offline emergency proxy recovery)<br>• Relocated all official icons & `Info.plist` to `crates/desktop/assets/`; updated `gateway/packaging/` to pure Rust GPUI<br>• Anchored `backup/pre-tauri-removal-02ff4ba`, deleted `gateway/app/` + `src-tauri/`, removed `exclude` from root `Cargo.toml`<br>• Verified `cargo tree` zero-Tauri, workspace checks, `gateway/extension` `bun test`, `verify-bundle.sh`, and post-removal Wayland screenshot | Final M4 gate passed (macOS host GUI/Keychain/signing noted as remaining target-OS verification) |

---

## 10. Confirmed v0.8+ Brand Theme System & Visual Reference Alignment (Locked)

Validated against `qioqio-gpui-visual-reference.html` and verified via real Linux KWin Wayland GPU screenshots:

### 10.1 Three Theme Families & Four Concrete Palettes (`theme/t3_theme.rs`, `domain/models.rs`)
Future agents MUST preserve all three families and default `QioQioCream`:
1. **`Light` (`ThemePreference::Light`)**: `#FFFFFF` canvas, `#F5F5F5` sidebar/status bar, `#202124` primary text, `#26282C` graphite accent, `#E7E8EA` active row.
2. **`Night` (`ThemePreference::Dark`)**: `#08090A` canvas, `#101112` sidebar/status bar, `#151617` surface, `#202123` elevated, `#F1F1F1` text, `#E4E5E8` silver accent, `#26272A` active row.
3. **`QioQio` Signature Family (Default)**:
   - **`QioQio Cream` (`cream`, default)**: `#FAF7F2` canvas, `#F1ECE5` sidebar/status bar, `#FFFCF8` surface, `#FFFFFF` elevated, `#22252C` ink text, `#545B65` secondary, `#62666C` muted, `#326DA0` Qio Blue accent (`on_accent #FFFFFF`), `#E3EDF5` active row, `#EAE5DD` hover, `#DCD3C9` border, `#E9E2D9` hairline.
   - **`QioQio Midnight` (`midnight`)**: `#15181D` canvas, `#191C21` sidebar/status bar, `#20242B` surface, `#292E36` elevated, `#F3ECE3` ivory text, `#BFC1C6` secondary, `#969BA3` muted, `#78B4E5` Qio Blue accent (`on_accent #141A20`), `#263748` active row, `#252A31` hover, `#3D424B` border, `#2B3037` hairline.
   - **`Follow System` (`system`)**: tracks OS light/dark appearance dynamically between `QioQioCream` and `QioQioMidnight`.

### 10.2 Locked Layout, Welcome, Flattened Pages & Silent Auto-Save
- **Single Persistent `264px` Sidebar**: Retained across `Workspace`, `Resources`, `Integrations`, and `Settings` with bottom-pinned `Settings` (`rail-mode-Settings`) + `v0.8`, underline `Threads | Projects` tabs, and density-aware (`36px` / `30px`) rows.
- **Empty New-Thread Welcome**: Unredrawn `52px` Cat-Q mark + calm heading + folder selector above centered `760px` Composer; strictly **capsule-free** quick actions (`icon + plain label`, zero pills/borders) below Composer.
- **Flattened Secondary Pages**: Horizontal underline sub-tabs (`render_page_subtabs`) inside centered `940px` canvas (`Resources`, `Integrations`, `Settings`), hairline-divided rows (`flat_hairline_list`), 3-family wireframe preview cards + conditional `Brand appearance` (`Cream` / `Midnight` / `Follow System`) radios, and bottom-bordered provider search.
- **Restrained StatusBar & Silent Auto-Save**: `29px` bottom status bar hosts `Local service online/offline`, 4-palette `Popover` theme menu (`sb-status-theme`), and silent `EN / 简体中文` switcher (`sb-status-lang`). Appearance & language changes apply immediately without toast spam; floating notifications (`toast.rs`) use neutral `1px` hairline border + `3px` left semantic strip + `28×28` icon chip + countdown bar (`Error` stays sticky).
