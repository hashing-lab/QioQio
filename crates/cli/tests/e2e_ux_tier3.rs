//! Tier 3 Opaque-Box + Headless TUI E2E Suite: Pairwise Cross-Feature Integrations (18 tests).
//!
//! Staged during Phase A against `PROJECT.md § Interface Contracts` and `TEST_INFRA.md`.
//! Every test runs 100% offline (`QIOQIO_OFFLINE=1` except loopback `ScopedNetProxy` tests using
//! `allow_local_network()`) with full `TestDir` / `$QIOQIO_HOME` / `$HOME` / locale isolation.

mod common;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::clipboard_notify::should_notify_idle;
use qioqio_cli::interactive::controller::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use qioqio_cli::interactive::palette::PaletteMode;
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::TokenUsage;
use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};
use qioqio_profiles::{CliOverrides, load_effective_profile_with_user};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_prefix_hash_stable, assert_pty_restored, read_events_jsonl,
    read_head_file, tool_call, write_local_dev_overlay, write_overlay_toml,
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
        step_count: 2,
        usage: TokenUsage {
            input_tokens: 1200,
            output_tokens: 300,
            cached_tokens: 900,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.75,
        head_event_id: Some("ev_2".to_owned()),
    }
}

#[path = "e2e_ux_tier3/cross_feature_01_09.rs"]
mod cross_feature_01_09;
#[path = "e2e_ux_tier3/cross_feature_10_18.rs"]
mod cross_feature_10_18;
