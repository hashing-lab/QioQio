---
name: qioqio-desktop-ui
description: >-
  Native Rust GPUI + gpui-kit 0.11.0 design system, anti-AI-slop review workflow,
  desktop microcopy standards, and offscreen GPU screenshot verification loop for
  QioQio Desktop (crates/desktop/). Use before designing, editing, or reviewing any
  QioQio Desktop UI screen, layout, theme, control, motion, overlay, or copy.
tags: [desktop, gpui, gpui-kit, ui, design-system, anti-slop, copywriting]
triggers:
  - crates/desktop
  - gpui
  - desktop ui
  - 去ai味
  - anti-slop
  - screenshot review
pinned: true
appendices:
  gpui-kit-desktop: references/gpui-kit-desktop.md
  anti-slop-review: references/anti-slop-review.md
  copywriting: references/copywriting.md
  visual-loop: references/visual-loop.md
---

# QioQio Desktop UI Skill (Native GPUI Craft & Anti-AI-Slop)

Apply this skill whenever designing, editing, or reviewing anything under `crates/desktop/`.
Keep desktop work native, quiet, legible, and token-driven — never Web-marketing style.

## 0. Mandatory Pre-Edit Desktop Design Read (1–3 lines)

Before touching UI code, commit to a concise Design Read in your reasoning/plan:
1. **Surface & Role**: Canvas, flat section (`style_flat_section`), embedded table/group (`style_surface_card`), or floating overlay (`style_floating_bubble` / `style_floating_panel` / `style_dialog_panel`).
2. **Density & Restraint Dials** (desktop workbench defaults): **low variance**, **restrained motion** (`motion.rs`), **clear scannable density** (no card-in-card soup, no decorative status-chip sprawl).
3. **Focus & Hierarchy**: At most **one** primary action (`ControlTone::Primary`) per focal region; every other action stays `Secondary` or `Ghost`.

Load the relevant on-demand reference before non-trivial work:
- Native GPUI Kit tokens, layout, states, overlays & motion: [references/gpui-kit-desktop.md](./references/gpui-kit-desktop.md)
- Anti-AI-slop catalog & 5-pass refinement (`critique` / `distill` / `quieter` / `clarify` / `polish`): [references/anti-slop-review.md](./references/anti-slop-review.md)
- Bilingual EN/ZH UI microcopy, buttons, empty states, errors & doc humanizing: [references/copywriting.md](./references/copywriting.md)
- Offscreen GPU screenshot capture & visual inspection loop: [references/visual-loop.md](./references/visual-loop.md)

## 1. Non-Negotiable Architecture & Implementation Boundaries

- **Pure Rust + GPUI + `gpui-kit = "=0.11.0"` ONLY**: NEVER embed HTML/WebView/React/Tailwind for app chrome, toolbars, drawers, overlays, or settings, and NEVER upgrade `gpui-kit` unprompted. (Sole exception: external web preview viewport `DockItem::Web` / `RightDockTab::Web` with `http://`/`https://` allowlist.)
- **Preserve Real Data & Capabilities**: Never replace live workspace panels, Gateway CRUD, Keychain secrets, OAuth, ACP adapters, approvals, File Tree, Diff, Terminal, or Session Tree with mock/demo fixtures.
- **Single Authoritative Typography & Control Metrics**:
  - Every view in `crates/desktop/src/ui/` MUST read text sizes from `palette.fonts.*` (`UiTypography` in `crates/desktop/src/theme/palette.rs`) or `palette.fs(...)` — NEVER `.text_xs()` / `.text_sm()` / `.text_base()` / `.text_lg()` / `.text_size(px(...))`.
  - Use `DesktopPalette` + `ControlMetrics` (`palette.controls.{compact_h, default_h, large_h, radius_sm, radius_md, radius_lg, icon_sm, icon_md, chevron_sz}`) and shared constructors in `crates/desktop/src/ui/controls.rs`.
  - **Zero `.xsmall()`** anywhere in `crates/desktop/src/ui/`.

## 2. Locked 3-Family Brand Theme System (`ThemePreference` + `ResolvedTheme`)

Never remove, rename, or replace the QioQio brand themes with generic zinc/purple palettes (`crates/desktop/src/theme/palette.rs` via `apply_desktop_theme_resolved`):
1. **QioQio Signature (Default Family)**:
   - **QioQio Cream** (`QioQioCream`): `#FAF7F2` canvas, `#F1ECE5` sidebar, `#FFFCF8` surface, `#FFFFFF` elevated, `#22252C` ink, `#326DA0` accent (`on_accent #FFFFFF`), `#E3EDF5` active row, `#DCD3C9` border, `#E9E2D9` hairline.
   - **QioQio Midnight** (`QioQioMidnight`): `#15181D` canvas, `#191C21` sidebar, `#20242B` surface, `#292E36` elevated, `#F3ECE3` ivory ink, `#78B4E5` accent (`on_accent #141A20`), `#263748` active row, `#3D424B` border, `#2B3037` hairline.
   - **Follow System** (`System`): resolves OS appearance between `QioQioCream` and `QioQioMidnight`.
2. **Classic Light** (`Light`): `#FFFFFF` canvas, `#F5F5F5` sidebar, `#202124` ink, `#26282C` graphite accent.
3. **Classic Night** (`Night`): `#08090A` canvas, `#101112` sidebar, `#151617` surface, `#F1F1F1` ink, `#E4E5E8` silver accent.
- **Logo**: Use the official unredrawn Cat-Q asset (`crates/desktop/assets/icons/icon.png`) only in brand header & empty welcome; never add decorative mascots or illustrations.

## 3. Locked Layout & Navigation Skeleton

- **Workspace Rail and Sidebar**:
  - Workspace mode: `60px` rail for New Thread, Home, Projects, Assets, Schedules, More and bottom Settings + resizable `248px` list for chronological or project-grouped threads, using concise single-concept Scheme A labels (avoid `A 与 B` / `A & B` compounds).
  - **Settings Navigation (Option 1 — Reused Left Sidebar, `crates/desktop/src/ui/sidebar/settings_sidebar.rs`)**: Entering `Settings` replaces both workspace columns with a `264px` sidebar containing `← Back` + live search (`settings-nav-search`) + 5 grouped vertical sections (`Preferences`, `Capabilities` [`Models` / `Skill` / `MCP` / `Extensions` / `Modules`], `Runtime`, `Workspace`, `System`), keeping Workspace distraction-free while preserving pinned right-hand Inspectors inside `Models`.
- **Empty New-Thread Welcome**: Centered Composer with **capsule-free** quick actions underneath (icon + plain label, zero rounded pill borders/fills).
- **Silent Auto-Save & Restrained Feedback**: Theme, variant, density, and language persist immediately without repetitive `"Saved"` toast popups.
- **Safety & Compliance**: Reserve `ControlTone::Danger` strictly for irreversible/destructive confirms (`Delete`, `Confirm High-Risk Allow`), never for `Cancel` / `Deny` / non-destructive `Reset`. Keep Antigravity reverse-proxy strictly `disabled` with hover tooltip `"QioQio 不支持滥用"` and zero enable controls.

## 4. Verification & Visual Deslop Gate (Required Before Claiming Done)

1. **Deterministic Anti-Slop & Typography Audit**:
   ```bash
   python3 skills/qioqio-desktop-ui/scripts/audit_ui_slop.py --changed
   ```
   (Omit `--changed` for a full `crates/desktop/src/ui/` scan; pass `--strict` on newly touched files to zero out advisories.)
2. **Headless UI Tests, Font Audit & Clippy**:
   ```bash
   ./crates/desktop/scripts/run-ui-tests.sh --all
   ```
3. **Offscreen GPU Screenshot Visual Review** (see [references/visual-loop.md](./references/visual-loop.md)):
   ```bash
   QIOQIO_HEADLESS_SHOTS="cream_chat,midnight_handoff,light_chat,night_chat,narrow_920,settings_en_20px" \
     ./crates/desktop/scripts/capture-headless.sh /tmp/qioqio-ui-review
   ```
   Inspect generated PNGs via `read_file` and run one explicit **`distill` + `quieter` + `polish`** pass before finishing.
4. **Code Scale Check** (when adding/refactoring modules): `python3 scripts/audit_code_size.py`.
