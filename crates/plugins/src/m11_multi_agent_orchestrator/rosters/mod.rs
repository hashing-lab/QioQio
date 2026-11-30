mod audit;
mod dev_squad;
mod shared;

pub(crate) use shared::outcome_from_subagent;

use audit::run_audit_wolfpack;
use dev_squad::run_dev_squad;

use std::sync::Arc;

use qioqio_core::{CoreResult, ExecutionContext, ExecutorRegistry};

use super::delegate::OrchestratorSubagentDelegate;
use super::roster_ctf::run_ctf_strike;
use super::types::{
    MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, RosterExecutionRequest,
    RosterExecutionResult, TeamRosterPreset,
};

pub(crate) async fn run_roster_preset(
    config: &MultiAgentOrchestratorConfig,
    executor_registry: &Arc<ExecutorRegistry>,
    options: &OrchestratorRuntimeOptions,
    delegate: &OrchestratorSubagentDelegate,
    req: RosterExecutionRequest,
    base_ctx: &ExecutionContext,
) -> CoreResult<RosterExecutionResult> {
    match req.preset {
        TeamRosterPreset::DevSquad => {
            run_dev_squad(config, executor_registry, options, delegate, req, base_ctx).await
        }
        TeamRosterPreset::AuditWolfpack => {
            run_audit_wolfpack(config, executor_registry, options, delegate, req, base_ctx).await
        }
        TeamRosterPreset::CtfStrike => {
            run_ctf_strike(config, executor_registry, options, delegate, req, base_ctx).await
        }
    }
}
