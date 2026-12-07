---
name: qioqio-desktop-ui
description: Design and implementation rules for QioQio Desktop (GPUI + gpui-kit 0.11.0). Enforces Anti-AI UI restraint, the 3-family theme system (Light / Night / QioQio Cream & Midnight), single persistent sidebar + flat underline pages, capsule-free quick actions, silent appearance auto-save, unified typography, and real Wayland screenshot verification.
---

# QioQio Desktop UI Skill (Locked Visual & Brand Principles)

Apply this skill whenever editing `crates/desktop/` or reviewing QioQio Desktop UI changes.

## 1. Non-Negotiable Architecture & Implementation Boundaries
- **Pure Rust + GPUI + `gpui-kit = "=0.11.0"` ONLY**: NEVER embed HTML/WebView, React, Tailwind, or web frameworks, and NEVER upgrade `gpui-kit` unprompted.
- **Preserve Real Data & Features**: Keep all existing workspace panels, Gateway CRUD, Keychain secrets, OAuth, ACP adapters, approvals, File Tree, Diff, Terminal, and Session Tree intact.
- **Single Authoritative Typography Scale**: Every view in `crates/desktop/src/ui/` MUST read text sizes from `palette.fonts.*` or `palette.fs(...)` — NEVER hardcoded `.text_xs()` / `.text_sm()` / `.text_size(px(...))`.

## 2. Locked 3-Family Brand Theme System (`ThemeFamily` + `ResolvedTheme`)
Do NOT remove, rename, or replace the QioQio signature themes with generic zinc/black palettes:
1. **QioQio Signature (Default Family)** (`ThemePreference::{QioQioCream, QioQioMidnight, System}`):
   - **QioQio Cream** (`cream`): `#FAF7F2` warm paper canvas, `#F1ECE5` sidebar/footer, `#FFFCF8` surface, `#FFFFFF` elevated, `#22252C` ink text, `#545B65` secondary, `#62666C` muted, `#326DA0` Qio Blue accent (`on_accent #FFFFFF`), `#E3EDF5` active row, `#EAE5DD` hover, `#DCD3C9` border, `#E9E2D9` hairline.
   - **QioQio Midnight** (`midnight`): `#15181D` warm graphite canvas, `#191C21` sidebar/footer, `#20242B` surface, `#292E36` elevated, `#F3ECE3` ivory text, `#BFC1C6` secondary, `#969BA3` muted, `#78B4E5` Qio Blue accent (`on_accent #141A20`), `#263748` active row, `#252A31` hover, `#3D424B` border, `#2B3037` hairline.
   - **Follow System** (`system`): dynamically resolves OS appearance between `QioQioCream` and `QioQioMidnight`.
2. **Classic Light** (`light` / `white`): `#FFFFFF` canvas, `#F5F5F5` sidebar, `#202124` ink, `#26282C` graphite accent, `#E7E8EA` active row.
3. **Classic Night** (`night` / `dark` / `black`): `#08090A` canvas, `#101112` sidebar, `#151617` surface, `#F1F1F1` ink, `#E4E5E8` silver accent, `#26272A` active row.
- Map all 4 palettes cleanly in `crates/desktop/src/theme/t3_theme.rs` via `apply_t3_theme_resolved` onto `gpui-kit` `ThemeColor`.
- **Logo**: Use the official unredrawn Cat-Q icon (`crates/desktop/assets/icons/icon.png`) in the top-left brand header and empty welcome hero. Never redraw or decorate the app with mascot novelties.

## 3. Information Architecture & Page Structure
- **Single Persistent 264px Sidebar** (visible across `Workspace`, `Resources`, `Integrations`, `Settings`; collapsible via header toggle / shortcut):
  - Top `48px` header: Cat-Q mark + `QioQio` + `← →` history + collapse.
  - Primary nav: `New Thread` (bold, `SquarePen` in `palette.accent`), `Providers & Models`, `Agents & Skills`.
  - Section bar: flat underline `Threads | Projects` tabs (no pill box) + `Search` & `Add Project` icon buttons.
  - Density-aware thread rows (`>=36px` comfortable / `>=30px` compact, scaling smoothly with UI fonts above `16px` and `line_height(relative(1.22))` so subtitles never clip at `20px`) grouped into Inbox, Active, Completed.
  - Sidebar Footer: `Settings` (`rail-mode-Settings`) on left + `v0.8` on right.
- **48px Top TitleBar**: Flat breadcrumb (`Project / Thread` or `Mode / Subtab`) with bounded `max_w` project/branch crumbs and `min_w(72px)` thread title so narrow `920px` windows remain readable + borderless branch badge + quiet right panel toggles (`Approvals`, `Files`, `Diff`, `Terminal`). Zero mode tabs in TitleBar.
- **29px Bottom StatusBar**:
  - Left: `Local service online/offline` dot -> Resources, 4-palette Theme Popover (`sb-status-theme` via `Size::Small` + `controls.radius_sm`), silent EN/ZH switcher (`sb-status-lang`).
  - Right: branch/agent metadata, `N% ctx`, quiet `Dev` drawer toggle (`sb-status-dev`).
- **Empty New-Thread Welcome**: `[52px Cat-Q Logo] -> Title -> Project Picker -> Centered 760px Composer -> Capsule-Free Quick Actions (icon + plain label, zero rounded borders/fills)`.
- **Flattened Resources / Integrations / Settings**: Centered `940px` pages using horizontal underline sub-tabs (`render_page_subtabs`) and hairline-divided rows directly on canvas (no secondary left subnav column or card-in-card nesting).

## 4. Shared Control System & Interaction Consistency
- **Authoritative Shared Controls (`crates/desktop/src/ui/controls.rs` & `T3Palette::controls: ControlMetrics`)**:
  - Use `ControlMetrics` (`radius_sm: 5px`, `radius_md: 6px`, `radius_lg: 8px`, font-scaled heights & `icon_sm`/`icon_md`) rather than per-page magic padding, height, or radii.
  - Use semantic constructors: `action_button` (`Primary`/`Secondary`/`Ghost`/`Danger`), `icon_button`, `select_trigger`, `toolbar_select_trigger` (capsule-free icon + label + chevron in Composer), `select_menu_row`, `segmented_control`, `numeric_stepper_with_reset` (keyboard stepping `←/→/+/−/0/r`, focus outline, quiet reset button when modified), and `code_theme_mini_swatch`.
  - **Prohibited**: Zero `.xsmall()` calls in `crates/desktop/src/ui/`. Never assign `ControlTone::Danger` to routine non-destructive actions (`Deny`, `Reject`, `Cancel`, `Reset` without data loss); reserve `Danger` for `Delete`, `Confirm High-Risk Allow`, and destructive confirms.
- **Context Ring Honesty & Escape Focus Restoration**: Hover displays a concise read-only Tooltip (`context_ring.rs`); clicking opens a controlled Popover (`context_popover_open`) showing truthful `active_context_est_tokens`, `last_input_tokens`, and known window capacity (`Unknown` when unreported — never fabricated fixed numbers), plus session-scoped compaction capability (`Supported | Unsupported | Unknown` via `active_compaction_capability()`). Live Native compaction runs asynchronously via `qioqio-harness compact` or `ClientFrame::Compact`, preserves original history, and appends `TimelineItem::ContextCompaction`. `Escape` / `CloseOverlays` dismisses open popovers and restores focus to `composer_input`.
- **Single-Source Constant Copy & Responsive Compact Composer**: Derive reset tooltips from defaults (`format_font_reset_tooltip` using `CODE_FONT_SIZE_DEFAULT = 13.5` / `UI_FONT_SIZE_DEFAULT = 16.0`), and keep the Composer footer toolbar wrapped (`flex_wrap`) with adaptive trigger max-widths so `cmp-ctx-ring-btn` and `cmp-send-circle` never clip at `1024×680` + `20px` UI scale.

## 5. Restraint, Auto-Save & Toast Hygiene
- **Silent Auto-Save**: Theme, variant, density, and language changes take effect and persist immediately without pushing repetitive `"Saved desktop.toml"` or `"Language updated"` toasts.
- **Mode-Aware Elevated Toast Stack**: Positioned dynamically per `PrimaryMode` — `Workspace`: top-right (`top: 56px, right: 16px`, below the 48px TitleBar, clear of Composer & Context Ring); secondary pages (`Settings` / `Resources` / `Integrations`): bottom-right (`bottom: 36px, right: 16px`, above the 29px StatusBar with `.pb_16()` scroll clearance so top headers and underline sub-tabs stay unobstructed). Uses neutral `1px` outer border + `3px` left semantic strip + `28×28` icon squircle + hover copy/close actions + `Clear all (N)` when stacked + auto-dismiss progress hairline (`Info`/`Success` `4.5s`, `Warning` `6.5s`, `Error` sticky).
- **Safe High-Risk Approvals**: Keep Standard vs High-Risk approvals clearly separated; `Allow Once` is never a loud primary button on high-risk actions, and Antigravity reverse-proxy stays strictly `disabled` with `"QioQio 不支持滥用"`.

## 6. Verification Gate (Before Claiming Done)
1. `./crates/desktop/scripts/run-ui-tests.sh --all` (runs headless GPUI `ui_interactions`, 0-hardcoded-font-size audit, `clippy --no-deps -p qioqio-desktop --all-targets -- -D warnings`, unit tests, and E2E wiring tests).
2. `./crates/desktop/scripts/capture-headless.sh <out_dir>` to render offscreen GPU control-matrix, 4-theme, popover, narrow-width (`920px`), and `20px`-font PNGs, then inspect with `read_file`.
3. `python3 scripts/audit_code_size.py` when adding/refactoring modules in `crates/desktop/`.
