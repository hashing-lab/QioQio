//! Tier 4 Opaque-Box + Headless TUI E2E Suite: Real-World Application Scenarios (9 scenarios).
//!
//! Covers all 9 end-to-end scenarios from `TEST_INFRA.md § Real-World Application Scenarios`:
//!   1. Zero-Friction First-Run Setup (`zh-CN`) + Pi Credential Import (`0600`) + `/doctor`
//!   2. Bilingual `Ctrl+K` Palette + NL `/settings` + `🟡 Reset Prefix` Hot-Swap Multi-Turn Chat
//!   3. Multi-Role Swarm HUD (`Planner -> Worker [acp] -> Reviewer`) + Narrow Collapse + Ctx/Cache
//!   4. Full Coding Loop: `@` File Picker + Paste Pill + `!` vs `!!` + `Ctrl+O` + `Ctrl+Y` (OSC 52)
//!   5. `/rewind` Dual-Mode Time Machine: Mode 1 Memory-Only vs Mode 2 Workspace Restore + Branching
//!   6. Actionable Net Interception Banner (`ScopedNetProxy` Block -> Allowlist `[2]` -> Retry + `$HOME` Blocked)
//!   7. Verification Self-Healing -> `/distill` `SKILL.md` Preview & Write -> `M02::refresh_index` Reuse
//!   8. Custom OpenAI-Compatible `/login` -> `external_ref` & `M10 Redactor` Scrubbing -> `/logout`
//!   9. PTY Full-Stack Terminal Lifecycle: `--ui tui` Resize + `Ctrl+K`/`Ctrl+Y`/Bell + `/new` & `/resume` + Clean Termios

mod common;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_pty_restored, assert_session_log_clean, count_payload_type,
    read_events_jsonl, read_head_file, tool_call, walk_lineage, write_local_dev_overlay,
    write_overlay_toml,
};

#[path = "e2e_ux_tier4/scenarios_s01_s05.rs"]
mod scenarios_s01_s05;
#[path = "e2e_ux_tier4/scenarios_s06_s09.rs"]
mod scenarios_s06_s09;
