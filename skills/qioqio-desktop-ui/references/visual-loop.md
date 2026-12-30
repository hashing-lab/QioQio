# Offscreen GPU Screenshot Visual Review Loop (Pure Rust GPUI)

Replaces Web-oriented headless Chrome checks with QioQio Desktop's native offscreen GPU
renderer (`WgpuHeadlessRenderer` on Linux Vulkan / `MetalHeadlessRenderer` on macOS).
Zero display server or visible window required.

---

## 1. Full Verification Pipeline

Run these steps in order before claiming any `crates/desktop/` UI change is complete:

### Step 1 · Deterministic Static Anti-Slop & Font Audit
```bash
# Fast scan of currently modified UI files
python3 skills/qioqio-desktop-ui/scripts/audit_ui_slop.py --changed

# Or audit specific touched files strictly
python3 skills/qioqio-desktop-ui/scripts/audit_ui_slop.py --strict --files crates/desktop/src/ui/path/to/file.rs
```
Fix all **Hard Violations** (zero hardcoded font sizes, zero `.xsmall()`). Review **Advisories**
(raw hex colors, ad-hoc `BoxShadow`, pill sprawl, AI-slop copy) and justify or fix each one.

### Step 2 · Headless Interaction Tests + Clippy
```bash
# Fast iteration (~1.5s): offline headless UI tests + typography audit
./crates/desktop/scripts/run-ui-tests.sh

# Pre-completion full gate: clippy (-D warnings) + lib + UI + E2E wiring tests
./crates/desktop/scripts/run-ui-tests.sh --all
```

### Step 3 · Targeted Offscreen GPU Screenshot Capture
Use `QIOQIO_HEADLESS_SHOTS` (comma-separated filter inside `crates/desktop/tests/headless_screenshots.rs`)
for fast, focused visual capture without rendering every showcase scene:

```bash
# Core 4-theme + narrow + large-font matrix
QIOQIO_HEADLESS_SHOTS="cream_chat,midnight_handoff,light_chat,night_chat,narrow_920,settings_en_20px" \
  ./crates/desktop/scripts/capture-headless.sh /tmp/qioqio-ui-review
```

Useful targeted presets (mix and match in `QIOQIO_HEADLESS_SHOTS`):
- **4-Theme Parity**: `cream_chat,midnight_handoff,light_chat,night_chat`
- **Responsive & Font Scale Stress**: `narrow_920,settings_en_20px,settings_keyboard_focus`
- **Popovers & Overlays**: `composer_ctx_popover,model_switch_popover,agent_switch_popover,quick_search_compact`
- **Right Dock & Contrast**: `right_dock_white_contrast,right_dock_label_fit,right_dock_single_toggle`
- **Settings & Worktrees**: `settings_env_consistency_cream,settings_code_theme,worktree_settings_cream`
- **Summary / Schedules**: `summary_cream_minimal,schedule_redesign_plans,schedule_redesign_create`
- **Standalone specialized tests** (run directly with cargo when editing those surfaces):
  ```bash
  QIOQIO_HEADLESS_SHOT_DIR=/tmp/qioqio-ui-review \
    cargo test --offline -p qioqio-desktop --test headless_screenshots \
    capture_thread_search_bar_shots -- --ignored --nocapture
  ```
- **Locale toggle**: prefix `QIOQIO_LANG=en-US` or `QIOQIO_LANG=zh-CN` (default `zh-CN`) to verify both languages.

---

## 2. Visual Inspection Protocol (via `read_file` on PNGs)

After capturing PNGs, inspect each relevant screenshot directly with `read_file` and check:

1. **Theme Fidelity (4 Themes)**:
   - `Cream` keeps warm paper `#FAF7F2` canvas + `#326DA0` accent; `Midnight` keeps `#15181D` warm graphite + `#F3ECE3` ivory ink (no muddy low-contrast borders or harsh pure-white boxes).
   - `Light` and `Night` stay neutral and crisp with no unintended warm/blue leaks.
2. **Deslop (`distill` + `quieter`) Visual Check**:
   - Spot any nested card-in-card borders, superfluous hairline dividers, or pill-badge clutter.
   - Check button weight balance: is there only one obvious primary focus point?
3. **Typography & CJK/Latin Alignment (`polish`)**:
   - Verify icon + text baselines align optically across Chinese and English labels.
   - Confirm `settings_en_20px` has zero clipped subtitles, wrapped button crashes, or overflowed badges.
4. **Narrow Window & Overlay Bounds**:
   - In `narrow_920`, verify breadcrumbs, right-dock toggles, composer toolbar (`cmp-ctx-ring-btn` + `cmp-send-circle`), and popovers stay fully inside bounds without clipping.
5. **Iterate**: If any visual defect shows up, fix the root cause in Rust, re-capture the affected shot, and re-inspect the updated PNG before finishing.
