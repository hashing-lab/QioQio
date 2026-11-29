mod common;

use std::fs;
use std::io::Write;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_failure_diagnostic, assert_prefix_hash_stable,
    count_payload_type, line_hash, read_events_jsonl, read_head_file, tool_call, walk_lineage,
    write_local_dev_overlay, write_overlay_toml,
};
use serde_json::{Value, json};

#[path = "e2e_core_events_and_tools/f02_event_log.rs"]
mod f02_event_log;
#[path = "e2e_core_events_and_tools/f03_prefix_and_masks.rs"]
mod f03_prefix_and_masks;
#[path = "e2e_core_events_and_tools/f05_dual_loop.rs"]
mod f05_dual_loop;
#[path = "e2e_core_events_and_tools/f08_core_tools.rs"]
mod f08_core_tools;
#[path = "e2e_core_events_and_tools/f09_tool_scheduler.rs"]
mod f09_tool_scheduler;
#[path = "e2e_core_events_and_tools/f11_deferred_codemode.rs"]
mod f11_deferred_codemode;
