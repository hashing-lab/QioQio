mod common;

use common::{
    EvalSuiteBuilder, EvalTaskSpec, HarnessCmd, MockScriptBuilder, TestDir,
    assert_failure_diagnostic, assert_prefix_hash_stable, count_payload_type, line_hash,
    mock_acp_agent_path, probe_bb_mcp_stdio, read_events_jsonl, read_head_file, tool_call,
    walk_lineage, write_local_dev_overlay, write_overlay_toml,
};
use serde_json::{Value, json};

#[path = "e2e_closed_loops/pairwise_cross_feature.rs"]
mod pairwise_cross_feature;
#[path = "e2e_closed_loops/closed_loop_scenarios.rs"]
mod closed_loop_scenarios;
