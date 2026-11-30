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

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use qioqio_cli::interactive::palette::PaletteMode;
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::TokenUsage;
use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_pty_restored, assert_session_log_clean, count_payload_type,
    read_events_jsonl, read_head_file, tool_call, walk_lineage, write_local_dev_overlay,
    write_overlay_toml,
};

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}

fn sample_metrics(model: &str) -> SessionMetrics {
    SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: model.to_owned(),
        step_count: 4,
        usage: TokenUsage {
            input_tokens: 4000,
            output_tokens: 600,
            cached_tokens: 3000,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.75,
        head_event_id: Some("ev_4".to_owned()),
    }
}

#[path = "e2e_ux_tier4/scenarios_s01_s05.rs"]
mod scenarios_s01_s05;
#[path = "e2e_ux_tier4/scenarios_s06_s09.rs"]
mod scenarios_s06_s09;
