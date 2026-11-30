use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_failure_diagnostic, assert_pty_restored,
    assert_session_log_clean, cli_fixture_path, count_payload_type, read_events_jsonl,
    read_head_file, tool_call, walk_lineage,
};
use crate::helpers::{chat_plain_cmd, chat_tui_cmd, find_payloads, tool_results_for};

#[path = "tier2/cli_session_f01_f03.rs"]
mod cli_session_f01_f03;
#[path = "tier2/signals_slash_hitl_f04_f06.rs"]
mod signals_slash_hitl_f04_f06;
#[path = "tier2/plain_tui_f07_f08.rs"]
mod plain_tui_f07_f08;
