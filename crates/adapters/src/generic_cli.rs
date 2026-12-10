use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, CoreError, CoreResult,
    EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, RunTermination, SessionStatus,
    TaskId, TokenUsage,
};
use qioqio_sandbox::{LocalSandboxConfig, SandboxPolicyInputs, run_confined_streaming};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericCliConfig {
    pub id: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub supported_roles: Vec<String>,
    pub prompt_via_stdin: bool,
}

impl GenericCliConfig {
    pub fn new(id: impl Into<String>, command: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            supported_roles: vec!["worker".to_owned()],
            prompt_via_stdin: true,
        }
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn with_envs<I, K, V>(mut self, env: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env
            .extend(env.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn with_supported_roles(mut self, roles: Vec<String>) -> Self {
        self.supported_roles = roles;
        self
    }

    pub fn with_prompt_via_stdin(mut self, enabled: bool) -> Self {
        self.prompt_via_stdin = enabled;
        self
    }
}

struct CliCancelGuard {
    task_id: TaskId,
    active: Arc<Mutex<HashMap<TaskId, CancellationToken>>>,
    bridge_handle: Option<JoinHandle<()>>,
}

impl Drop for CliCancelGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.bridge_handle.take() {
            handle.abort();
        }
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(&self.task_id);
    }
}

pub struct GenericCliAdapter {
    config: GenericCliConfig,
    capabilities: AgentCapabilities,
    active_cancels: Arc<Mutex<HashMap<TaskId, CancellationToken>>>,
}

impl GenericCliAdapter {
    pub fn new(config: GenericCliConfig) -> Self {
        let executor_kind = ExecutorKind::GenericCli {
            command: config.command.display().to_string(),
        };
        let capabilities = AgentCapabilities {
            executor_kind,
            supports_mcp: false,
            supports_streaming: true,
            supports_blackboard: false,
            supports_cancel: true,
            declared_tools: Vec::new(),
            supported_roles: config.supported_roles.clone(),
        };
        Self {
            config,
            capabilities,
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn config(&self) -> &GenericCliConfig {
        &self.config
    }
}

#[async_trait]
impl AgentExecutor for GenericCliAdapter {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::GenericCli {
            command: self.config.command.display().to_string(),
        }
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.capabilities
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        if ctx.is_cancelled() {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        ctx.session.set_status(SessionStatus::Active).await?;
        ctx.session.set_budget_limits(task.budget).await?;

        let executor_kind = self.kind();
        let executor_id = self.config.id.clone();

        let task_token = CancellationToken::new();
        {
            let mut guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.insert(task.task_id.clone(), task_token.clone());
        }

        let bridge_handle = ctx.cancel_rx.clone().map(|mut caller_rx| {
            let bridge_token = task_token.clone();
            tokio::spawn(async move {
                loop {
                    if *caller_rx.borrow() {
                        bridge_token.cancel();
                        break;
                    }
                    tokio::select! {
                        changed = caller_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            if *caller_rx.borrow() {
                                bridge_token.cancel();
                                break;
                            }
                        }
                        _ = bridge_token.cancelled() => break,
                    }
                }
            })
        });

        let _cancel_guard = CliCancelGuard {
            task_id: task.task_id.clone(),
            active: Arc::clone(&self.active_cancels),
            bridge_handle,
        };

        let full_prompt = if task.static_system_prefix.is_empty() {
            task.prompt.clone()
        } else {
            format!("{}\n\n{}", task.static_system_prefix, task.prompt)
        };

        let rendered_args: Vec<String> = self
            .config
            .args
            .iter()
            .map(|a| a.replace("{prompt}", &full_prompt))
            .collect();

        let mut merged_env = self.config.env.clone();
        merged_env.extend(ctx.env.clone());
        merged_env.insert(
            "QIOQIO_SESSION_ID".to_owned(),
            ctx.session_id.as_str().to_owned(),
        );
        merged_env.insert(
            "QIOQIO_AGENT_ID".to_owned(),
            ctx.agent_id.as_str().to_owned(),
        );
        if let Some(bb_path) = &ctx.blackboard_path {
            merged_env.insert(
                "QIOQIO_BLACKBOARD_PATH".to_owned(),
                bb_path.display().to_string(),
            );
        }

        let (cancel_watch_tx, cancel_watch_rx) = tokio::sync::watch::channel(task_token.is_cancelled());
        let watch_token = task_token.clone();
        let watch_bridge = AbortOnDropHandle::new(tokio::spawn(async move {
            watch_token.cancelled().await;
            let _ = cancel_watch_tx.send(true);
        }));

        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        let stream_session = Arc::clone(&ctx.session);
        let stream_agent_id = ctx.agent_id.clone();
        let stream_kind = executor_kind.clone();
        let stream_exec_id = executor_id.clone();
        let stream_task = AbortOnDropHandle::new(tokio::spawn(async move {
            while let Some((stream, content)) = line_rx.recv().await {
                let _ = stream_session
                    .append_event(EventEnvelope::new(
                        None,
                        stream_agent_id.clone(),
                        stream_kind.clone(),
                        EventPayload::ExternalAgentOutput {
                            executor_id: stream_exec_id.clone(),
                            stream,
                            content,
                            is_final: false,
                        },
                    ))
                    .await;
            }
        }));

        let writable_paths = ctx
            .sandbox_handle
            .as_ref()
            .map(|h| h.writable_paths.clone())
            .unwrap_or_else(|| vec![ctx.work_dir.clone()]);
        let denied_paths = ctx
            .sandbox_handle
            .as_ref()
            .map(|h| h.denied_paths.clone())
            .unwrap_or_default();
        let network_allowed = ctx
            .sandbox_handle
            .as_ref()
            .is_some_and(|h| h.network_allowed);
        let read_only_rootfs = ctx
            .sandbox_handle
            .as_ref()
            .is_some_and(|h| h.writable_paths.is_empty());
        let cfg = LocalSandboxConfig::default();
        let inputs = SandboxPolicyInputs {
            workspace_root: &ctx.workspace_root,
            work_dir: &ctx.work_dir,
            writable_paths: &writable_paths,
            denied_paths: &denied_paths,
            extra_read_paths: &[],
            network_allowed,
            read_only_rootfs,
            tmp_dir: None,
            cfg: &cfg,
        };

        let prog_str = self.config.command.to_string_lossy().into_owned();
        let max_wall_secs = task.budget.max_wall_secs;
        let outcome_res = run_confined_streaming(
            &prog_str,
            &rendered_args,
            &ctx.work_dir,
            &merged_env,
            self.config.prompt_via_stdin.then_some(full_prompt),
            max_wall_secs,
            cancel_watch_rx,
            line_tx,
            &inputs,
        )
        .await;

        watch_bridge.abort();
        let _ = stream_task.await;

        let exec_out = outcome_res.map_err(|err| {
            CoreError::InvalidState(format!(
                "failed to spawn CLI command '{}': {err}",
                self.config.command.display()
            ))
        })?;

        if exec_out.cancelled {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        let final_output = exec_out.stdout;
        if exec_out.timed_out {
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::ExternalAgentOutput {
                        executor_id,
                        stream: "stdout".to_owned(),
                        content: String::new(),
                        is_final: true,
                    },
                ))
                .await?;
            ctx.session.set_status(SessionStatus::Failed).await?;
            let steps = ctx.session.increment_step().await?;
            let head_event_id = ctx.session.head_event().await?;
            return Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind,
                final_output,
                steps,
                usage: TokenUsage::default(),
                head_event_id,
                verified: false,
                termination: RunTermination::BudgetExceeded {
                    reason: format!("max_wall_secs ({max_wall_secs}) exceeded"),
                },
            });
        }

        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                executor_kind.clone(),
                EventPayload::ExternalAgentOutput {
                    executor_id,
                    stream: "stdout".to_owned(),
                    content: String::new(),
                    is_final: true,
                },
            ))
            .await?;

        let (verified, termination) = if exec_out.exit_code == 0 {
            (true, RunTermination::Completed)
        } else {
            (
                false,
                RunTermination::Blocked {
                    reason: format!("CLI process failed with exit code {}", exec_out.exit_code),
                },
            )
        };

        ctx.session
            .set_status(if verified {
                SessionStatus::Completed
            } else {
                SessionStatus::Failed
            })
            .await?;
        let steps = ctx.session.increment_step().await?;
        let head_event_id = ctx.session.head_event().await?;
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind,
            final_output,
            steps,
            usage: TokenUsage::default(),
            head_event_id,
            verified,
            termination,
        })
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
