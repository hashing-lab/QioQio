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

use qioqio_cli::interactive::clipboard_notify::should_notify_idle;
use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};
use qioqio_profiles::{CliOverrides, load_effective_profile_with_user};
use serde_json::json;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_pty_restored, read_events_jsonl,
    read_head_file, tool_call, write_local_dev_overlay, write_overlay_toml,
};

#[path = "e2e_ux_tier3/cross_feature_01_09.rs"]
mod cross_feature_01_09;
#[path = "e2e_ux_tier3/cross_feature_10_18.rs"]
mod cross_feature_10_18;
