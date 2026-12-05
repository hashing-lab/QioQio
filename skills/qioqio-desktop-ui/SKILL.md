---
name: qioqio-desktop-ui
description: Design and implementation rules for QioQio Desktop (GPUI + gpui-kit 0.11.0). Enforces Anti-AI UI restraint, QioQio Cream/Midnight/System native themes, 4-mode IA, productized live Gateway views, safe high-risk approvals, and real Wayland screenshot verification.
---

# QioQio Desktop UI Skill (Locked M4.1 Visual Baseline)

Apply this skill whenever editing `crates/desktop/` or reviewing QioQio Desktop UI changes.

## 1. Visual Baseline & Brand Identity
- **Locked Baseline Screenshots**: `docs/v0.8/visual_baseline/` (approved M4.1 real Wayland captures).
- **Themes** (mapped directly onto `gpui-kit = "=0.11.0"` native `ThemeColor` in `crates/desktop/src/theme/t3_theme.rs` — NEVER upgrade `gpui-kit` unprompted and NEVER build a parallel theme engine):
  - **QioQio Cream** (primary brand showcase light theme): `#FAF7F2` canvas, `#F1ECE5` rail/sidebar/titlebar, `#FFFCF8` elevated surface, `#22252C` ink text, `#326DA0` cat-eye blue accent.
  - **QioQio Midnight** (default dark theme): `#15181D` canvas, `#191C21` rail/sidebar/titlebar, `#20242B` surface, `#F3ECE3` ivory text, `#78B4E5` cat-eye blue accent.
  - **Follow System**: resolves OS dark/light appearance dynamically.
- **Logo**: Use the official unredrawn Cat-Q icon in `crates/desktop/assets/icons/icon.png` inside the 48px Left Rail header (pixel-aligned with the 48px TitleBar hairline). Never redraw or decorate the app with cat novelty motifs.

## 2. Information Architecture (4-Mode Rail)
- **48px Left Rail**: `Workspace` / `Resources` / `Integrations` (top) + **`Settings` pinned at bottom**.
- **Zero Duplicate Navigation**:
  - Never put mode tabs in the TitleBar.
  - Never put a second `Settings` icon in the Workspace Sidebar footer.
  - Hide developer/mock debug controls from production chrome by default (accessible only from `Settings → Diagnostics & Advanced` or `Ctrl+Shift+D`).
- **Workspace**: Preserve the mature legacy T3 Code Workspace (`sidebar.rs`, `messages_timeline.rs`, `composer.rs`, `diff_panel.rs`, `terminal_drawer.rs`).
- **Global Approvals**: TitleBar compact `Bell + count` trigger → flat non-blocking right Approvals Drawer + inline HITL cards + full audit history in `Settings → Security & Approvals`.

## 3. Strict Anti-AI UI Rules
Reference Zed, Linear, Raycast, macOS native apps, and the existing T3 Code Workspace.
1. **Flat by default**: Prefer surface contrast and 1px subtle hairlines over bordered boxes. **Never nest cards inside cards** (`GroupBox` stacking).
2. **Text before badge**: Plain text + icon + hierarchy ALWAYS win over pills/tags. **Never wrap** file paths, model names, Git branches, worktree names, session counts, `Keychain`, `unpriced`, or execution states in rounded capsules.
3. **Space before border**: Use generous padding (`12px–16px` rows, `20px–24px` section gaps) before adding borders.
4. **Neutral by default**: Ordinary metadata stays muted/neutral; reserve accent blue for focus/primary intent and amber/red for real warnings/errors.
5. **Productized Lists (Resources / Integrations / Settings)**:
   - Use user-friendly display names, clear provider/app icons, and truthful connection/key states from real `qioqiod` APIs.
   - **Never expose destructive `Remove`/`Delete` buttons directly on every list row** — place them inside a detail inspector or explicit action menu with confirmation.
   - **Never fabricate** stats cards, decorative charts, fake USD costs, or mock rows on live Gateway pages.
   - Keep `Settings → General & Appearance` clean and native (auto-save visual preferences immediately); put technical ports, internal `RuntimePhase`, TOML/SQLite paths, and diagnostics checks under `Settings → Diagnostics & Advanced`.

## 4. Safe High-Risk Approvals
- Visually and behaviorally separate **Standard** vs **High-Risk** approvals.
- For **High-Risk** approvals:
  - **NEVER** style `Allow Once` as the prominent blue primary button.
  - Clearly display the exact command/action, target scope, risk explanation, and M10 safety reason.
  - Keep **safe action (`Deny`)** prominent/default and require explicit secondary confirmation for destructive execution.
  - Strictly respect M10 and backend safety policies; UI must never bypass underlying denial rules.

## 5. Verification Gate (Before Claiming Done)
1. `RUSTC_WRAPPER="" cargo clippy --offline -p qioqio-desktop --no-deps --all-targets -- -D warnings`
2. `RUSTC_WRAPPER="" cargo test --offline -p qioqio-desktop` (including real `qioqiod` E2E tests)
3. Capture and visually inspect **real GPU-rendered `qioqio-desktop` Wayland screenshots** connected to live `qioqiod` in **BOTH QioQio Cream AND QioQio Midnight** (`1440×900` and `1080×720`) using `read_file`. Clearly distinguish real daemon actions from offline presets.
