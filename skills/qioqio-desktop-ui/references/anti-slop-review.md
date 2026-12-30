# Anti-AI-Slop Catalog & 5-Pass Desktop Review Workflow

Distilled from `pbakaus/impeccable` and `Dammyjay93/interface-design`, adapted strictly for
native Rust GPUI desktop workbenches (`crates/desktop/`).

---

## 1. Desktop AI-Slop Anti-Patterns (Detect & Eliminate)

| # | AI-Slop Tell | What It Looks Like in GPUI | Native QioQio Fix |
| :--- | :--- | :--- | :--- |
| 1 | **Card-in-card soup** | Bordered rounded `div` wrapping bordered rows inside another bordered panel | Flatten inner groups with `style_flat_section` (single `1px` `border_subtle` hairline) and `gap_3`/`gap_4` spacing. Keep at most **1** `style_surface_card` depth. |
| 2 | **Status-chip / pill soup** | Rows cluttered with 3+ `.rounded_full()` colored capsules, glowing `"Live"` badges, or bordered quick-action pills | Use `controls::status_label` (tiny dot + plain text, zero capsule border) for real state; use plain icon + label (`toolbar_select_trigger` / capsule-free actions) for controls. |
| 3 | **AI kickers / eyebrow noise** | Gratuitous uppercase tags (`CAPABILITIES`, `AI POWERED`, `WORKSPACE OVERVIEW`) stacked above ordinary headings | Delete decorative eyebrows. Reserve `fonts.micro` muted labels strictly for true structural separators (`bubble_section_heading`, sidebar nav group titles). |
| 4 | **Gradient / glow / glass leakage** | Purple-blue gradients, soft glowing shadows on flat cards, fake translucency, or uncalibrated CSS-scale `BoxShadow` | Stick strictly to the 4 `DesktopPalette` surface tiers (`bg_canvas` / `bg_sidebar` / `bg_surface` / `bg_surface_elevated`) and `floating_bubble_shadow` for popovers only. |
| 5 | **Metric drift & raw literals** | Per-file `h(px(28.0))`, `rounded(px(10.0))`, `.xsmall()`, `.text_sm()`, or raw `rgb(0x...)` hex values | Lock heights/radii to `palette.controls.*`, sizes to `palette.fonts.*`, and colors to `DesktopPalette` tokens. Never invent a 4th button height. |
| 6 | **Hierarchy inflation** | Two or more `ControlTone::Primary` buttons competing in one panel/modal, or `ControlTone::Danger` on `Cancel`/`Deny` | Keep **at most one** `Primary` CTA per view/dialog. Demote peer actions to `Secondary` or `Ghost`. Reserve `Danger` exclusively for irreversible deletion or high-risk confirmation. |
| 7 | **Truncated or colliding CJK/Latin** | Labels clipping without `min_w_0()`, icons sitting visibly above CJK text, or toolbar items wrapping off-screen at `920px` / `20px` font | Add `min_w_0()` + `.truncate()` on flex text nodes, wrap single-line icon+label text in `inline_label` / `optical_text_align`, and test `narrow_920` + `settings_en_20px`. |
| 8 | **Chatty toast & fake chrome** | Popping `"Saved!"` toast on every theme/toggle click, or displaying fabricated context-window limits when unreported | Persist appearance/preferences silently; display `"Unknown"` when capacity is unreported (truthful accounting). |

---

## 2. The 5-Pass Desktop Refinement Workflow

Run these focused passes (either selectively on user request, or sequentially after building a new screen/panel):

### Pass 1 · `critique` (Structural & Heuristic Review)
Inspect the code and rendered screenshot as a first-time user:
1. Can you identify the screen's single primary task within 2 seconds?
2. Is any information duplicated across TitleBar, sidebar, panel header, and body?
3. Are all interactive states (hover, focus, selected, disabled, empty, error) truthful and distinguishable?
4. Do narrow (`920px`) and large-font (`20px`) layouts hold up without clipping or overlap?

### Pass 2 · `distill` (Subtract Until Only Signal Remains)
Aggressively remove chrome that does not change user understanding or action:
- Strip redundant wrapper boxes, double borders, and divider lines where whitespace already separates groups.
- Remove decorative icons, filler subtitles, and low-value status badges that repeat surrounding context.
- Collapse nested card layouts into hairline-divided flat sections (`style_flat_section`).

### Pass 3 · `quieter` (Lower Visual Noise & Contrast Tension)
Calm down overly loud components:
- Reduce competing accent fills: only the single primary action or active selection bar earns `palette.accent`.
- Replace bright colored pills with `text_secondary` / `text_muted` metadata or `status_label`.
- Replace loud solid borders with `border_subtle`, and drop heavy shadows from non-floating surfaces.
- Verify dark themes (`Midnight`, `Night`) do not have harsh white borders (use `floating_bubble_border` for elevated rims).

### Pass 4 · `clarify` (Copy & Information Architecture)
Apply [copywriting.md](./copywriting.md):
- Replace vague buttons (`OK`, `Submit`, `Apply`) with explicit `Action + Object` labels (`Save proxy`, `Delete thread`).
- Keep navigation labels concise single concepts (Scheme A; no `A & B` compounds).
- Make empty states and error states concrete, calm, and actionable.

### Pass 5 · `polish` (Final Pixel & Scale Pass)
Before shipping:
- Verify spacing uses the `2 / 4 / 8 / 12 / 16 / 24 / 32` rhythm consistently across sibling rows.
- Check optical vertical centering (`inline_label` / `optical_text_align`) on every icon + CJK/Latin row.
- Verify `Escape` focus restoration and keyboard focus rings (`settings_keyboard_focus`).
- Confirm all 4 themes (`Cream`, `Midnight`, `Light`, `Night`) maintain clean legibility and contrast.

---

## 3. Preventing Cross-Session Design Drift

Unlike Web apps that keep a separate `.interface-design/system.md`, QioQio Desktop's living design memory is enforced directly in code:
- **Palette & Typography SSOT**: `crates/desktop/src/theme/palette.rs` (`DesktopPalette`, `UiTypography`, `ControlMetrics`, `OpticalTextMetrics`)
- **Control & Surface SSOT**: `crates/desktop/src/ui/controls.rs`
- **Motion SSOT**: `crates/desktop/src/ui/motion.rs`
- **Static Gate**: `skills/qioqio-desktop-ui/scripts/audit_ui_slop.py` + `crates/desktop/scripts/run-ui-tests.sh`

Whenever a recurring layout pattern appears in 2+ views, extract or reuse a helper in `controls.rs` instead of copying raw `div().rounded(...).border_1()...` styling across files.
