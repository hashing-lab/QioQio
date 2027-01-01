//! Profile loading, LLM/sandbox/plugin wiring, ACP policy guards, and CLI subcommand execution.

pub mod acp_eval;
pub mod acp_exec;
pub mod acp_guard;
pub(crate) mod acp_harness_bridge;
pub mod acp_scan;
pub mod assembly;
pub mod asset_cmd;
pub mod blackboard;
pub mod capabilities_cmd;
pub mod commands;
pub mod compact_cmd;
pub mod completion;
pub mod curate_cmd;
pub mod daemon_attach;
pub mod daemon_bridge;
pub mod debate;
pub mod driver_frontier;
pub(crate) mod driver_frontier_ast_telemetry;
pub(crate) mod driver_frontier_council;
pub(crate) mod driver_frontier_helpers;
pub(crate) mod driver_frontier_parse;
pub(crate) mod driver_frontier_pool;
pub(crate) mod driver_frontier_seed;
pub mod driver_session;
pub mod eval_cmd;
pub mod exec_run;
pub mod external_exec;
pub mod fact_cmd;
pub mod fact_sync;
pub mod fact_ui;
pub mod frontier_sweep;
pub mod harness_mcp;
pub mod llm;
pub mod llm_chain;
pub(crate) mod mcp_loader;
pub mod mission_cmd;
pub(crate) mod model_override;
pub mod orchestration;
pub mod plugin_configs;
pub mod profile;
pub mod redteam_cmd;
pub mod reflect_cmd;
pub mod remote_cmd;
pub mod schedule_cmd;
pub(crate) mod stream_json;
pub(crate) mod timeout_scale;
pub mod worker_cmd;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_acp;
#[cfg(test)]
mod tests_acp_hardening;
#[cfg(test)]
mod tests_acp_it6;
#[cfg(test)]
mod tests_cyber_invariance;
#[cfg(test)]
mod tests_frontier_adaptive;
#[cfg(test)]
mod tests_frontier_carrier;
#[cfg(test)]
mod tests_frontier_driver;
#[cfg(test)]
mod tests_frontier_long_horizon;
#[cfg(test)]
mod tests_frontier_resilience;
#[cfg(test)]
mod tests_frontier_upgrade;
#[cfg(test)]
mod tests_frontier_upgrade_pool;
#[cfg(test)]
mod tests_replay;

pub(crate) const DEFAULT_STATIC_PREFIX: &str = "You are qioqio-harness, an autonomous software engineering, security audit, and multi-agent reasoning harness.";

#[allow(unused_imports)]
pub(crate) use acp_exec::{
    AcpLiveRuntime, build_acp_executor, build_acp_executor_with_runtime, build_generic_cli_executor,
};
#[allow(unused_imports)]
pub(crate) use assembly::{assemble_plugins_and_tools, assemble_plugins_and_tools_with_handles};
pub use asset_cmd::exec_asset;
pub use blackboard::{exec_bb, exec_bb_mcp};
pub use capabilities_cmd::{exec_mcp_cli, exec_skill_cli, format_capabilities_cli_text};
pub use harness_mcp::exec_harness_mcp;
pub use fact_cmd::{exec_fact, exec_fact_mcp};
pub use redteam_cmd::{exec_pyrit_mcp, exec_redteam, format_redteam_cli_text};
pub(crate) use blackboard::{open_blackboard_store, resolve_blackboard_path};
pub(crate) use commands::compute_replay_stats;
pub use commands::{
    exec_agents, exec_recommend, exec_replay, exec_tree, format_replay_stats_text,
};
pub use daemon_attach::{exec_attach, parse_attach_target};
pub use daemon_bridge::exec_daemon;
pub use remote_cmd::exec_remote;
pub use schedule_cmd::{
    exec_schedule_cli, execute_schedule_slash, execute_schedule_slash_with_home,
    format_schedule_cli_text,
};
pub use compact_cmd::exec_compact;
pub(crate) use debate::run_coordinated_group_debate;
pub use eval_cmd::exec_eval;
pub use exec_run::{exec_run, exec_run_with_resume, exec_run_with_resume_continue};
pub use mission_cmd::exec_mission;
pub use worker_cmd::exec_worker;
pub use stream_json::{
    exec_run_stream_json, exec_run_stream_json_with_resume,
    exec_run_stream_json_with_resume_continue,
};
pub(crate) use exec_run::{effective_model_for_role, is_external_executor, make_agent_task};
pub(crate) use external_exec::{
    build_external_sandbox_spec, execute_external_with_guards,
    external_writable_paths_cover_workspace,
};
#[allow(unused_imports)]
pub(crate) use llm::{
    build_llm_for_role, build_llm_for_role_with_guard, build_llm_for_role_with_guard_and_tracker,
};
pub(crate) use orchestration::run_hybrid_orchestration;
#[allow(unused_imports)]
pub(crate) use plugin_configs::{
    SandboxProxySource, apply_sandbox_mode_override, build_local_sandbox_config,
    build_m06_sandbox_config, build_m06_sandbox_config_with_session, build_sandbox_provider,
    build_sandbox_provider_with_proxy, grant_session_dir_path_scopes, resolve_sandbox_mode,
};
pub use profile::{load_effective_profile, load_effective_profile_5layer, resolve_profiles_dir};
#[cfg(test)]
pub(crate) use profile::load_effective_profile_5layer_with;
pub(crate) use profile::{
    apply_env_context_overrides, apply_env_profile_defaults, apply_env_web_research_override,
    is_offline_env, parse_sandbox_kind_str,
};
