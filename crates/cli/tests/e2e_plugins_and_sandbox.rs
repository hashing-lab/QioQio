mod common;

use std::fs;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_failure_diagnostic, count_payload_type,
    mock_acp_agent_path, probe_bb_mcp_stdio, read_events_jsonl, tool_call, write_local_dev_overlay,
    write_overlay_toml,
};
use serde_json::{Value, json};

#[path = "e2e_plugins_and_sandbox/f04_plugins.rs"]
mod f04_plugins;
#[path = "e2e_plugins_and_sandbox/f06_llm_failover.rs"]
mod f06_llm_failover;
#[path = "e2e_plugins_and_sandbox/f07_sandboxes.rs"]
mod f07_sandboxes;
#[path = "e2e_plugins_and_sandbox/f10_skills.rs"]
mod f10_skills;
#[path = "e2e_plugins_and_sandbox/f13_adapters.rs"]
mod f13_adapters;
#[path = "e2e_plugins_and_sandbox/f14_bb_mcp.rs"]
mod f14_bb_mcp;
#[path = "e2e_plugins_and_sandbox/f15_output_compression.rs"]
mod f15_output_compression;
#[path = "e2e_plugins_and_sandbox/f16_verifier.rs"]
mod f16_verifier;
#[path = "e2e_plugins_and_sandbox/f17_clean_critic.rs"]
mod f17_clean_critic;
#[path = "e2e_plugins_and_sandbox/f18_scope_redaction.rs"]
mod f18_scope_redaction;
#[path = "e2e_plugins_and_sandbox/f19_swarm.rs"]
mod f19_swarm;
