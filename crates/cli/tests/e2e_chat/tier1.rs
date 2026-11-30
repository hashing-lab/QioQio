use std::fs;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_lineage_excludes,
    assert_prefix_hash_stable, assert_pty_restored, assert_session_log_clean,
    assert_stdout_free_of_tracing, cli_fixture_path, count_payload_type, read_events_jsonl,
    read_head_file, tool_call, walk_lineage, write_overlay_toml,
};
use crate::helpers::{
    chat_plain_cmd, chat_tui_cmd, extract_tree_head_id, find_default_session_dir, find_payloads,
    tool_results_for,
};

#[path = "tier1/entry_sessions_f01_f03.rs"]
mod entry_sessions_f01_f03;
#[path = "tier1/steering_slash_hitl_f04_f06.rs"]
mod steering_slash_hitl_f04_f06;
#[path = "tier1/plain_tui_f07_f08_and_entry_defaults.rs"]
mod plain_tui_f07_f08_and_entry_defaults;
