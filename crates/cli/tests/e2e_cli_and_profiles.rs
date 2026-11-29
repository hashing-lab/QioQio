mod common;

use std::fs;

use common::{
    EvalSuiteBuilder, EvalTaskSpec, HarnessCmd, MockScriptBuilder, TestDir,
    assert_failure_diagnostic, profiles_dir, read_events_jsonl, tool_call, write_overlay_toml,
};
use serde_json::{Value, json};

#[path = "e2e_cli_and_profiles/cli_f01.rs"]
mod cli_f01;
#[path = "e2e_cli_and_profiles/bb_f12.rs"]
mod bb_f12;
#[path = "e2e_cli_and_profiles/profiles_f20.rs"]
mod profiles_f20;
