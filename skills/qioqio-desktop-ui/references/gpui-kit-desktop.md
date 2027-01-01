# Native GPUI Kit Desktop Design Guide (QioQio Mapping)

Normative desktop conventions synthesized from `gpui-kit-design-guides` and mapped 1:1 onto
`crates/desktop/src/theme/` and `crates/desktop/src/ui/`. Treat these as **requirements**, not inspiration.

---

## 1. Desktop Before Web Convention

- Prioritize native desktop ergonomics over Web SaaS patterns:
  - Stable window chrome, `60px` rail + `248px` workspace list or `264px` settings sidebar, resizable dockable right panels, keyboard navigation, deep context menus, and scannable dense views.
  - Avoid hero marketing stacks, oversized vertical padding, floating card walls, and breakpoint-driven mobile reflow tricks.
- **Button vs. Link**:
  - Use a `Button` (`action_button` / `control_button` / `icon_button`, using `ControlTone::Ghost` when it must read quietly) for **every** in-app command.
  - Reserve `Link` strictly for external `http://`/`https://` URLs or email addresses.

---

## 2. Tokens Before Values

Never scatter raw hex colors, arbitrary pixel font sizes, or one-off corner radii in `crates/desktop/src/ui/`.

### Color Tokens (`crates/desktop/src/theme/palette.rs` -> `DesktopPalette`)
- **Surfaces**: `bg_canvas` -> `bg_sidebar` / `bg_titlebar` -> `bg_surface` -> `bg_surface_elevated`.
- **Interactive rows**: `bg_row_hover`, `bg_row_active`, `palette.action_hover()`.
- **Borders**: `border_subtle` (hairlines & embedded surfaces), `border` (dialogs, inputs, crisp rims), `border_focus` (keyboard focus rings).
- **Text**: `text_primary`, `text_secondary`, `text_muted`, `on_accent`.
- **Semantics**: `accent` / `accent_soft`, `success` / `success_soft`, `warning` / `warning_soft`, `danger` / `danger_soft`, `status_running`.
- **Overlay scrims**: `palette.modal_scrim()`, `palette.search_scrim()`, `palette.lightbox_scrim()`.
- Always map theme switches through `apply_desktop_theme` / `apply_desktop_theme_resolved` so `gpui-kit` widgets stay synchronized across all 4 resolved themes (`QioQioCream`, `QioQioMidnight`, `Light`, `Night`).

### Typography & Optical Alignment (`UiTypography` + `OpticalTextMetrics`)
- Read sizes exclusively from `palette.fonts.*`:
  - `micro`: timestamps, keyboard hints, popover group captions (`bubble_section_heading`)
  - `xs`: secondary metadata, captions, compact buttons, `status_label`
  - `sm`: standard controls, tabs, list rows, breadcrumbs
  - `body`: chat prose, primary body text
  - `lg`: section & modal headings
  - `hero`: empty-thread welcome headline only
  - `code`: monospace code, diffs, terminal (with `palette.mono_font_family` via `resolve_mono_font_family`)
- **CJK + Latin Centerline Alignment**: GPUI's baseline placement causes CJK fallback fonts with tall `hhea.ascent` headroom to sit slightly below adjacent SVG icons. Always use `controls::inline_label(...)` or `controls::optical_text_align(...)` for single-line icon+label controls and badges.

### Spacing Scale & `ControlMetrics`
- Stick to the disciplined spacing progression: **`2, 4, 8, 12, 16, 24, 32 px`** (`gap_0p5` / `gap_1` / `gap_2` / `gap_3` / `gap_4` / `gap_6` / `gap_8`). Treat spacing as structural grouping, not random padding.
- Read control dimensions from `palette.controls` (`ControlMetrics::from_ui_scale`):
  - Heights: `compact_h` (`26px` base), `default_h` (`30px` base), `large_h` (`36px` base)
  - Radii: `radius_sm` (`5px`), `radius_md` (`6px`), `radius_lg` (`8px`), `FLOATING_BUBBLE_RADIUS` (`12px`), `FLOATING_PANEL_RADIUS` (`14px`)
  - Icons: `icon_sm`, `icon_md`, `chevron_sz`
- Use `ControlSize::Compact` specifically for dense toolbars, tree rows, tables, and inspectors — never as a hack to cram an overcrowded form.

---

## 3. Surface Containment Hierarchy (`crates/desktop/src/ui/controls.rs`)

Pick the **lowest** elevation tier that communicates structure cleanly:

| Tier | Helper in `controls.rs` | When to Use |
| :--- | :--- | :--- |
| 0. Bare canvas | None | Primary reading panes, welcome screen, toolbar strips |
| 1. Flat section | `style_flat_section` | Settings / inspector groups separated by a single `border_subtle` top hairline — **no box wrap** |
| 2. Embedded card | `style_surface_card` | One self-contained table, code preview, or grouped form; **never nest another card inside it** |
| 3. Floating bubble | `style_floating_bubble` | Context menus, dropdowns, compact popovers (`12px` radius + calibrated dual-layer GPUI Gaussian shadow) |
| 4. Floating panel | `style_floating_panel` | Command palette, quick search, floating inspectors (`14px` radius) |
| 5. Dialog modal | `style_dialog_panel` (or native `Dialog`/`AlertDialog`) | Task-blocking confirmations and forms over `palette.modal_scrim()` |

> **GPUI Shadow Physics**: GPUI's `BoxShadow::blur_radius` is Gaussian sigma (~CSS blur / 2). Never copy CSS `blur(24px)` numbers into GPUI — reuse `floating_bubble_shadow(palette)` to avoid muddy gray haze.

---

## 4. Shared Controls & Complete Interaction States

Reuse authoritative constructors in `crates/desktop/src/ui/controls.rs`:
- `action_button`, `control_button`, `send_button`, `icon_button`, `row_icon_button` (use `row_icon_button` over tinted rows so Ghost hover remains legible!)
- `select_trigger`, `toolbar_select_trigger` (capsule-free composer toolbar selector), `select_menu_row`, `bubble_menu_row`, `bubble_divider`, `bubble_section_heading`, `style_menu_row`
- `segmented_control`, `numeric_stepper`, `numeric_stepper_with_reset`, `code_theme_mini_swatch`
- `empty_state` (text-only embedded collection empty state), `status_label` (non-interactive dot + explicit text)

Every interactive control must exhibit distinct, truthful states:
- **Hover** (`bg_row_hover` / `action_hover`), **Focus** (`border_focus` keyboard focus outline), **Active/Selected** (`bg_row_active`), **Disabled** (clear reduced contrast + non-interactive), **Loading** (explicit progress cue without layout shift), **Validation** (inline reason near field), **Destructive** (`ControlTone::Danger` only when irreversible).

---

## 5. Overlays, Focus & Motion Discipline

- **Overlays & Dismissal**:
  - Pressing `Escape` (`CloseOverlays`) must dismiss the topmost popover/menu/modal and return focus to its trigger (or `composer_input` in Workspace).
  - Clicking outside a popover or menu must dismiss it cleanly without swallowing unrelated state.
  - Guard against viewport clipping at `920px` and `1024×680` with `20px` UI font scale (`min_w_0()` + `.truncate()` on flex labels, `flex_wrap` on dense composer toolbars).
- **Motion (`crates/desktop/src/ui/motion.rs`)**:
  - Stay within calibrated durations (`DURATION_FAST_MS = 140`, `DURATION_NORMAL_MS = 200`, `NAVIGATION_MS = 260`).
  - Never animate entrance opacity from `0.0` (start `>= 0.18` / `NAVIGATION_START = 0.55`) and never animate box dimensions from zero (prevents frame-0 zero-bound glitches).
  - Always honor `App::reduce_motion`.
  - **Animation key hygiene**: Only structural navigation enters animation keys — NEVER put timers, search queries, edited strings, selected provider IDs, or record IDs in animation keys.
