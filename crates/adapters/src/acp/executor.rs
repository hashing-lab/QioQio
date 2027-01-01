use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, CoreError, CoreResult,
    ExecutionContext, ExecutorKind, TaskId,
};

use super::adapter::{AcpAgentAdapter, wall_cancel_grace_windows};
use super::executor_phases::OuterConnectOutcome;

/// Env flag (in the adapter's env map) that enables Zed-style persistent ACP
/// sessions without code changes, e.g. via `[acp_templates.<name>.env]` in a
/// profile TOML.
pub const ENV_PERSISTENT_SESSION: &str = "QIOQIO_ACP_PERSISTENT_SESSION";

/// Env flag (in task/context env) that suppresses all MCP server injection for ACP runs
/// (used by M11 ACP subagent hard steering so ACP subagents never rely on MCP).
pub const ENV_DISABLE_MCP_INJECTION: &str = "QIOQIO_ACP_DISABLE_MCP";

pub(super) fn env_flag_truthy(val: Option<&String>) -> bool {
    matches!(
        val.map(String::as_str),
        Some(v) if v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("true")
    )
}

#[async_trait]
impl AgentExecutor for AcpAgentAdapter {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Acp {
            adapter: self.config.adapter_name.clone(),
        }
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.capabilities
    }

    // Thin delegation: the real run flow lives in the phase methods
    // (exec_phase_setup / exec_phase_connect / exec_phase_finalize) split across
    // acp/executor_phases.rs and acp/executor_connect.rs.
    #[allow(clippy::too_many_lines)]
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let (mut st, abs_cwd, mcp_servers, merged_env) =
            self.exec_phase_setup(&task, ctx).await?;
        let max_wall_secs = st.max_wall_secs;
        let mut outer_budget_rx = st.budget_rx.clone();
        let mut outer_supervisor_rx = st.supervisor_rx.clone();
        let grace_ms = self.config.cancel_grace_ms;
        let wall_deadline = if max_wall_secs > 0 {
            Some(tokio::time::Instant::now() + Duration::from_secs(max_wall_secs))
        } else {
            None
        };

        // Persistent sessions can be enabled via adapter config, per-task metadata
        // (used by M11 ACP hard steering), or the `QIOQIO_ACP_PERSISTENT_SESSION` env flag.
        let persistent = self.config.persistent_session
            || task
                .metadata
                .get("persistent_session")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            || env_flag_truthy(self.config.env.get(ENV_PERSISTENT_SESSION))
            || env_flag_truthy(ctx.env.get(ENV_PERSISTENT_SESSION));
        let outer_outcome = if persistent {
            self.exec_phase_persistent(&task, abs_cwd, mcp_servers, merged_env, &mut st, wall_deadline)
                .await
        } else {
            let connect_fut = self.exec_phase_connect(
                &task,
                abs_cwd,
                mcp_servers,
                merged_env,
                st.stream_tx.clone(),
                st.executor_id.clone(),
                &st.task_token,
                st.budget_rx.clone(),
                st.supervisor_rx.clone(),
                st.result_slot.clone(),
                wall_deadline,
            );

            let outer_grace = Duration::from_millis(grace_ms.saturating_add(250));
            let (_, wall_outer_grace) = wall_cancel_grace_windows(max_wall_secs, grace_ms);
            let token_outer_grace = Duration::from_millis(grace_ms.saturating_add(150));
            tokio::select! {
                biased;
                res = connect_fut => OuterConnectOutcome::Finished(res),
                _ = async {
                    st.task_token.cancelled().await;
                    tokio::time::sleep(outer_grace).await;
                } => OuterConnectOutcome::Cancelled,
                _ = async {
                    match wall_deadline {
                        Some(deadline) => {
                            tokio::time::sleep_until(deadline + wall_outer_grace).await;
                        }
                        None => std::future::pending().await,
                    }
                } => OuterConnectOutcome::WallTimedOut,
                _ = async {
                    loop {
                        if outer_budget_rx.borrow().is_some() {
                            break;
                        }
                        if outer_budget_rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                    tokio::time::sleep(token_outer_grace).await;
                } => OuterConnectOutcome::TokenBudgetExceeded,
                _ = async {
                    loop {
                        if outer_supervisor_rx.borrow().is_some() {
                            break;
                        }
                        if outer_supervisor_rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(grace_ms.max(2_500).saturating_add(1_500))).await;
                } => OuterConnectOutcome::SupervisorInterrupted,
            }
        };

        self.exec_phase_finalize(&task, ctx, st, outer_outcome).await
    }

    async fn cancel(&self, task_id: &TaskId) -> CoreResult<()> {
        let token = {
            let guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.get(task_id).cloned()
        };
        if let Some(token) = token {
            token.cancel();
        }
        Ok(())
    }
}
