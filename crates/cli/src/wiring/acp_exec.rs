use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use qioqio_adapters::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpMcpInjectionMode as AdapterMcpInjectionMode,
    AcpPermissionPolicy, GenericCliAdapter, GenericCliConfig,
};
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, CoreError, CoreResult,
    ExecutionContext, ExecutorKind, SessionId, TaskId,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, BlackboardBackend, ProfileConfig, RoleBinding,
};

use super::acp_guard::AcpPolicyGuard;
use super::profile::expand_env_template;

type ScopedPersistentAdapters =
    Arc<std::sync::Mutex<HashMap<(SessionId, PathBuf), Arc<AcpAgentAdapter>>>>;

struct ScopingAcpExecutor {
    role_name: String,
    resolved_binding: RoleBinding,
    profile: ProfileConfig,
    session_id: SessionId,
    hitl: Arc<dyn HitlApprover>,
    exe_path: Option<PathBuf>,
    bb_backend: BlackboardBackend,
    bb_path: PathBuf,
    command: String,
    adapter_name: String,
    base_adapter: Arc<AcpAgentAdapter>,
    active: Arc<std::sync::Mutex<HashMap<TaskId, Arc<AcpAgentAdapter>>>>,
    scoped_persistent: ScopedPersistentAdapters,
}

impl ScopingAcpExecutor {
    fn build_adapter_with_guard(&self, guard: Arc<AcpPolicyGuard>) -> AcpAgentAdapter {
        let perm_policy = match self.resolved_binding.effective_acp_permission_policy() {
            AcpPermissionPolicyConfig::DenyAll => AcpPermissionPolicy::DenyAll,
            AcpPermissionPolicyConfig::ApproveSafeOnly => {
                let g = Arc::clone(&guard);
                AcpPermissionPolicy::Custom(Arc::new(move |view| g.evaluate_safe_only(view)))
            }
            AcpPermissionPolicyConfig::ApproveSafeAndBlackboard => {
                let g = Arc::clone(&guard);
                AcpPermissionPolicy::Custom(Arc::new(move |view| {
                    g.evaluate_safe_and_blackboard(view)
                }))
            }
            AcpPermissionPolicyConfig::ApproveBlackboardAndWorkspace => {
                let g = Arc::clone(&guard);
                AcpPermissionPolicy::Custom(Arc::new(move |view| {
                    g.evaluate_blackboard_and_workspace(view)
                }))
            }
            AcpPermissionPolicyConfig::DelegateHitl => {
                let g = Arc::clone(&guard);
                let role = self.role_name.clone();
                let sid = self.session_id.clone();
                let approver = Arc::clone(&self.hitl);
                AcpPermissionPolicy::AsyncCustom(Arc::new(move |view| {
                    let g = Arc::clone(&g);
                    let role = role.clone();
                    let sid = sid.clone();
                    let approver = Arc::clone(&approver);
                    Box::pin(async move {
                        g.evaluate_delegate_hitl(view, &role, &sid, &approver).await
                    })
                }))
            }
        };

        let mcp_injection_mode = match self.resolved_binding.effective_mcp_injection_mode() {
            AcpMcpInjectionMode::AcpNative => AdapterMcpInjectionMode::AcpNative,
            AcpMcpInjectionMode::PiMcpJson => AdapterMcpInjectionMode::PiMcpJson,
            AcpMcpInjectionMode::Both => AdapterMcpInjectionMode::Both,
        };
        let supports_mcp_injection = self
            .resolved_binding
            .acp_template
            .as_deref()
            .and_then(|name| self.profile.acp_templates.get(name))
            .is_none_or(|tpl| tpl.supports_mcp_injection);

        let mut cfg = AcpAgentAdapterConfig::new(
            format!("acp-{}", self.role_name),
            &self.adapter_name,
            &self.command,
        )
        .with_args(self.resolved_binding.effective_acp_args().iter().cloned())
        .with_supported_roles(vec![self.role_name.clone()])
        .with_permission_policy(perm_policy)
        .with_auto_inject_blackboard_mcp(supports_mcp_injection)
        .with_mcp_injection_mode(mcp_injection_mode)
        // Profile-schema opt-in (role > acp_template); still complements the
        // C1 `QIOQIO_ACP_PERSISTENT_SESSION` env toggle checked in the
        // adapter executor (`config || env`).
        .with_persistent_session(self.resolved_binding.effective_persistent_session());

        for (k, v) in &self.resolved_binding.env {
            cfg = cfg.with_env(k.clone(), expand_env_template(v));
        }

        if let Some(exe) = &self.exe_path {
            cfg = cfg
                .with_env("QIOQIO_HARNESS_BIN", exe.display().to_string())
                .with_blackboard_mcp_command(exe)
                .with_blackboard_mcp_args([
                    "bb-mcp".to_owned(),
                    "--blackboard".to_owned(),
                    self.bb_path.display().to_string(),
                    "--backend".to_owned(),
                    match self.bb_backend {
                        BlackboardBackend::SqliteWal => "sqlite".to_owned(),
                        BlackboardBackend::JsonlGit => "jsonl".to_owned(),
                        BlackboardBackend::InMemory => "jsonl".to_owned(),
                    },
                    "--default-lease-secs".to_owned(),
                    self.profile
                        .plugins
                        .config
                        .m04_state_blackboard
                        .default_lease_secs
                        .to_string(),
                ]);
        }

        AcpAgentAdapter::new(cfg)
    }
}

struct ActiveAcpCleanup {
    task_id: TaskId,
    active: Arc<std::sync::Mutex<HashMap<TaskId, Arc<AcpAgentAdapter>>>>,
}

impl Drop for ActiveAcpCleanup {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active.lock() {
            guard.remove(&self.task_id);
        }
    }
}

#[async_trait]
impl AgentExecutor for ScopingAcpExecutor {
    fn id(&self) -> &str {
        self.base_adapter.id()
    }

    fn kind(&self) -> ExecutorKind {
        self.base_adapter.kind()
    }

    fn capabilities(&self) -> &AgentCapabilities {
        self.base_adapter.capabilities()
    }

    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        if ctx.work_dir == ctx.workspace_root && ctx.sandbox_handle.is_none() {
            return self.base_adapter.execute(task, ctx).await;
        }
        let persistent_requested = self.resolved_binding.effective_persistent_session()
            || task
                .metadata
                .get("persistent_session")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            || matches!(
                ctx.env.get("QIOQIO_ACP_PERSISTENT_SESSION").map(String::as_str),
                Some("1" | "true" | "TRUE")
            );
        let scoped_key = (ctx.session_id.clone(), ctx.work_dir.clone());
        let scoped = if persistent_requested
            && let Ok(map) = self.scoped_persistent.lock()
            && let Some(existing) = map.get(&scoped_key)
        {
            Arc::clone(existing)
        } else {
            let guard = Arc::new(
                AcpPolicyGuard::for_execution(
                    &self.profile,
                    &ctx.workspace_root,
                    &ctx.work_dir,
                    ctx.sandbox_handle.as_ref(),
                )
                .map_err(|err| {
                    CoreError::InvalidState(format!("failed to scope ACP policy guard: {err}"))
                })?,
            );
            let built = Arc::new(self.build_adapter_with_guard(guard));
            if persistent_requested
                && let Ok(mut map) = self.scoped_persistent.lock()
            {
                map.insert(scoped_key, Arc::clone(&built));
            }
            built
        };
        let task_id = task.task_id.clone();
        if let Ok(mut map) = self.active.lock() {
            map.insert(task_id.clone(), Arc::clone(&scoped));
        }
        let _cleanup = ActiveAcpCleanup {
            task_id,
            active: Arc::clone(&self.active),
        };
        scoped.execute(task, ctx).await
    }

    async fn cancel(&self, task_id: &TaskId) -> CoreResult<()> {
        let maybe_scoped = self
            .active
            .lock()
            .ok()
            .and_then(|map| map.get(task_id).cloned());
        if let Some(scoped) = maybe_scoped {
            scoped.cancel(task_id).await
        } else {
            self.base_adapter.cancel(task_id).await
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_acp_executor(
    role_name: &str,
    binding: &RoleBinding,
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_id: SessionId,
    hitl: Arc<dyn HitlApprover>,
    exe_path: Option<&Path>,
    bb_backend: BlackboardBackend,
    bb_path: &Path,
) -> Result<Arc<dyn AgentExecutor>> {
    let resolved = binding.resolve_acp(&profile.acp_templates)?;
    let command = resolved
        .acp_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("ACP role '{role_name}' missing acp_command"))?
        .to_owned();
    let adapter_name = resolved
        .adapter_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&command)
        .to_owned();

    let base_guard = Arc::new(AcpPolicyGuard::from_profile(profile, workspace_root)?);
    let active = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let placeholder_adapter = Arc::new(AcpAgentAdapter::new(AcpAgentAdapterConfig::new(
        format!("acp-{role_name}"),
        &adapter_name,
        &command,
    )));
    let mut scoping = ScopingAcpExecutor {
        role_name: role_name.to_owned(),
        resolved_binding: resolved,
        profile: profile.clone(),
        session_id,
        hitl,
        exe_path: exe_path.map(Path::to_path_buf),
        bb_backend,
        bb_path: bb_path.to_path_buf(),
        command,
        adapter_name,
        base_adapter: placeholder_adapter,
        active,
        scoped_persistent: Arc::new(std::sync::Mutex::new(HashMap::new())),
    };
    scoping.base_adapter = Arc::new(scoping.build_adapter_with_guard(base_guard));
    Ok(Arc::new(scoping))
}

pub(crate) fn build_generic_cli_executor(
    role_name: &str,
    binding: &RoleBinding,
    exe_path: Option<&Path>,
) -> Result<Arc<dyn AgentExecutor>> {
    let command = binding
        .cli_command
        .as_deref()
        .or(binding.acp_command.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("generic_cli role '{role_name}' missing cli_command"))?;
    let mut cfg = GenericCliConfig::new(format!("cli-{role_name}"), command)
        .with_args(binding.cli_args.iter().cloned())
        .with_supported_roles(vec![role_name.to_owned()]);
    for (k, v) in &binding.env {
        cfg = cfg.with_env(k.clone(), expand_env_template(v));
    }
    if let Some(exe) = exe_path {
        cfg = cfg.with_env("QIOQIO_HARNESS_BIN", exe.display().to_string());
    }
    Ok(Arc::new(GenericCliAdapter::new(cfg)))
}
