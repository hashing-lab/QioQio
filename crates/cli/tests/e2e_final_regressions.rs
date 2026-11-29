mod common;

use std::sync::{Arc, Barrier};
use std::thread;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_failure_diagnostic, assert_prefix_hash_stable,
    count_payload_type, line_hash, mock_acp_agent_path, read_events_jsonl, tool_call,
    write_local_dev_overlay, write_overlay_toml,
};
use serde_json::{Value, json};

#[path = "e2e_final_regressions/code_audit.rs"]
mod code_audit;
#[path = "e2e_final_regressions/pentest_bb_r1_policies.rs"]
mod pentest_bb_r1_policies;
#[path = "e2e_final_regressions/r2_read_only_audit.rs"]
mod r2_read_only_audit;
#[path = "e2e_final_regressions/m1_it2_challenger.rs"]
mod m1_it2_challenger;
#[path = "e2e_final_regressions/m1_it3_it4_bypasses.rs"]
mod m1_it3_it4_bypasses;
#[path = "e2e_final_regressions/m1_it5_nested_cmd.rs"]
mod m1_it5_nested_cmd;
#[path = "e2e_final_regressions/m1_it6_uri_chaining.rs"]
mod m1_it6_uri_chaining;
#[path = "e2e_final_regressions/r3_hitl_gating.rs"]
mod r3_hitl_gating;
#[path = "e2e_final_regressions/r3_r4_lease_eval.rs"]
mod r3_r4_lease_eval;
#[path = "e2e_final_regressions/v011_regressions.rs"]
mod v011_regressions;
#[path = "e2e_final_regressions/b1_progress_and_audit.rs"]
mod b1_progress_and_audit;
