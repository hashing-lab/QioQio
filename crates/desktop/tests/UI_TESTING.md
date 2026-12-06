# QioQio Desktop — Headless UI Automation Guide (for Agents & CI)

QioQio Desktop ships a real headless GPUI UI test harness powered by `gpui-kit` `test-support` (`#[gpui_kit::test]` + `TestWindowExt`). Tests render the real `DesktopShell` view tree inside a deterministic `1360x900` headless window with **zero display server required** (runs in ~1.5s on Linux, macOS, and CI).

## Quick Commands

```bash
# Fast offline headless UI interaction & layout regression suite + unified font audit (~1.5s)
./crates/desktop/scripts/run-ui-tests.sh

# Real LLM E2E: headless DesktopShell UI -> real qioqio-harness -> real OpenRouter (`openrouter/free`)
# Reads key from QIOQIO_TEST_OPENROUTER_API_KEY, OPENROUTER_API_KEY, or ~/.qioqio/test-openrouter.env
./crates/desktop/scripts/run-ui-tests.sh --live

# Full desktop verification (clippy -D warnings + all unit/integration/UI tests)
./crates/desktop/scripts/run-ui-tests.sh --all

# Run a single UI test by name
cargo test -p qioqio-desktop --test ui_interactions ui_model_picker
```

## Reusable Harness (`tests/ui_harness/mod.rs`)

Import `ui_harness::UiDriver` inside any `#[gpui_kit::test]` function:

| Helper | Purpose |
|---|---|
| `UiDriver::launch(cx)` | Mount isolated `DesktopShell` (`1360x900`, in-memory SQLite, temp TOML, no daemon spawn) |
| `UiDriver::launch_empty_thread(cx)` | Mount `DesktopShell` positioned on a fresh empty thread |
| `UiDriver::launch_with_preset(cx, PresetId)` | Mount `DesktopShell` preloaded with a simulator preset |
| `ui.click(cx, id)` / `ui.hover(cx, id)` | Simulate mouse click / hover and flush a real GPUI layout+paint frame |
| `ui.press(cx, "escape")` / `ui.input(cx, "...")` | Simulate named keystroke or text input and flush frame |
| `ui.assert_visible(cx, id)` / `ui.assert_absent(cx, id)` | Assert element is rendered with non-zero bounds inside viewport (catches clipping/overflow!) or absent |
| `ui.assert_horizontally_aligned(cx, id_a, id_b, tol)` | Assert vertical centers match within `tol` logical px |
| `ui.bounds(cx, id)` / `ui.find(cx, id)` | Inspect real layout bounds, `disabled()`, `focused()`, `value()`, `visible()` |
| `ui.seed_completed_turn(cx, prompt, reply)` | Insert a completed User + Assistant turn and return `(user_msg_id, turn_id)` |
| `ui.open_model_picker(cx)` / `ui.close_model_picker(cx)` | Open / close the unified Model + Reasoning + Routing popover |
| `ui.open_agent_picker(cx)` / `ui.open_permission_picker(cx)` | Open the Agent or Codex-style Permission popover |
| `ui.navigate_rail(cx, PrimaryMode)` | Switch left primary rail (`Workspace`, `Resources`, `Integrations`, `Settings`) |
| `ui.store_read(cx, \|s\| ...)` / `ui.store_update(cx, \|s\| ...)` | Inspect or mutate `DesktopStore` state |
| `ui.composer_text(cx)` | Read current text inside the live composer `TextareaState` |

## Making Custom Elements Testable (Zero Production Overhead)

- Standard `gpui-kit` widgets (`Button`, `Input`, `Textarea`, `Popover`, `Scrollable`) register their `ElementId` automatically.
- For custom interactive `div().id("...")` or `h_flex().id("...")` elements, import `gpui_kit::base::TestSupportExt as _;` and chain `.test_support()`.
- Under `#[cfg(not(feature = "test-support"))]` (production builds), `.test_support()` compiles away to an exact no-op (`self`) with zero runtime or layout cost.

## Coverage Checklist (in `tests/ui_interactions.rs`)

1. Model + Reasoning + Routing popover stays open across Model/Provider/Effort/Routing clicks and closes on `Done`.
2. Agent switching: direct switch on empty thread; active thread opens `agent-switch-dialog` secondary confirmation, preserves original session on Cancel, and creates a new compacted handoff session on Confirm.
3. Codex-style Permission switcher (`Supervised` / `Plan` / `Full access`) aligned horizontally with `+` attach and Send buttons.
4. Message action bars: Assistant `Fork` creates branched thread; User `Revert` truncates timeline and restores original prompt into composer.
5. Auth error banner exposes real `Retry`, `Add API Key`, `Self-Check`, and `Dismiss` actions (zero hardcoded mock failover buttons).
6. Anti-abuse compliance redline: disabled Antigravity reverse proxy template & channel buttons remain strictly non-selectable/disabled.
7. Visual geometry & unified typography: Rail `Settings` vs Sidebar footer horizontal alignment (`<= 2px`), font preset clicks (`14 / 16 / 20`).
8. Command Palette open/close lifecycle & Sidebar `Threads / Projects` + `New Thread` flow.
