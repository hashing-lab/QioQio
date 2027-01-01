use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use qioqio_adapters::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpEventObserver,
    AcpMcpInjectionMode as AdapterMcpInjectionMode, AcpPermissionDecision, AcpPermissionPolicy,
    GenericCliAdapter, GenericCliConfig,
};
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, CoreError, CoreResult,
    ExecutionContext, ExecutorKind, SandboxHandle, SessionId, TaskId,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, BlackboardBackend, ProfileConfig, RoleBinding,
};

use super::acp_guard::AcpPolicyGuard;
use super::harness_mcp::HarnessMcpBridge;
use super::profile::expand_env_template;
use crate::policy::RuntimePolicyPlugin;

/// Live runtime bindings passed into ACP executors so mid-turn `switch_scenario`
/// updates permission policies immediately, exposes `qioqio-harness` control/memory MCP tools,
/// and streams real-time ACP events into the outer-loop harness observer.
#[derive(Clone, Default)]
pub(crate) struct AcpLiveRuntime {
    pub runtime_policy: Option<Arc<RuntimePolicyPlugin>>,
    pub harness_mcp: Option<Arc<HarnessMcpBridge>>,
    pub event_observer: Option<Arc<dyn AcpEventObserver>>,
}

type ScopedPersistentAdapters =
    Arc<std::sync::Mutex<HashMap<(SessionId, PathBuf), Arc<AcpAgentAdapter>>>>;

pub(crate) struct ScopingAcpExecutor {
    role_name: String,
    resolved_binding: RoleBinding,
    profile: ProfileConfig,
    workspace_root: PathBuf,
    session_id: SessionId,
    hitl: Arc<dyn HitlApprover>,
    exe_path: Option<PathBuf>,
    bb_backend: BlackboardBackend,
    bb_path: PathBuf,
    command: String,
    adapter_name: String,
    live_runtime: AcpLiveRuntime,
    base_adapter: Arc<AcpAgentAdapter>,
    active: Arc<std::sync::Mutex<HashMap<TaskId, Arc<AcpAgentAdapter>>>>,
    scoped_persistent: ScopedPersistentAdapters,
}

impl ScopingAcpExecutor {
    pub(crate) async fn shutdown_persistent(&self) {
        self.base_adapter.shutdown_persistent().await;
        let scoped: Vec<Arc<AcpAgentAdapter>> = self
            .scoped_persistent
            .lock()
            .map(|mut map| map.drain().map(|(_, a)| a).collect())
            .unwrap_or_default();
        for adapter in scoped {
            adapter.shutdown_persistent().await;
        }
    }

    fn build_adapter_with_guard(
        &self,
        work_dir: PathBuf,
        sandbox_handle: Option<SandboxHandle>,
        guard: Arc<AcpPolicyGuard>,
    ) -> AcpAgentAdapter {
        let fallback_policy = self.resolved_binding.effective_acp_permission_policy();
        let perm_policy = if let Some(rp) = &self.live_runtime.runtime_policy {
            let rp = Arc::clone(rp);
            let role = self.role_name.clone();
            let sid = self.session_id.clone();
            let approver = Arc::clone(&self.hitl);
            let ws_root = self.workspace_root.clone();
            AcpPermissionPolicy::AsyncCustom(Arc::new(move |view| {
                let rp = Arc::clone(&rp);
                let role = role.clone();
                let sid = sid.clone();
                let approver = Arc::clone(&approver);
                let ws_root = ws_root.clone();
                let work_dir = work_dir.clone();
                let sandbox_handle = sandbox_handle.clone();
                Box::pin(async move {
                    let live_profile = rp.profile_snapshot();
                    let live_policy = live_profile
                        .roles
                        .get(&role)
                        .and_then(|binding| binding.resolve_acp(&live_profile.acp_templates).ok())
                        .map(|resolved| resolved.effective_acp_permission_policy())
                        .unwrap_or(fallback_policy);
                    if live_policy == AcpPermissionPolicyConfig::DenyAll {
                        return AcpPermissionDecision::Deny {
                            reason: format!("policy DenyAll denied '{}'", view.title),
                        };
                    }
                    let live_guard = match AcpPolicyGuard::for_execution(
                        &live_profile,
                        &ws_root,
                        &work_dir,
                        sandbox_handle.as_ref(),
                    ) {
                        Ok(g) => g,
                        Err(err) => {
                            return AcpPermissionDecision::Deny {
                                reason: format!(
                                    "fail-closed live ACP policy guard error for '{}': {err}",
                                    view.title
                                ),
                            };
                        }
                    };
                    match live_policy {
                        AcpPermissionPolicyConfig::DenyAll => AcpPermissionDecision::Deny {
                            reason: format!("policy DenyAll denied '{}'", view.title),
                        },
                        AcpPermissionPolicyConfig::ApproveSafeOnly => {
                            live_guard.evaluate_safe_only(&view)
                        }
                        AcpPermissionPolicyConfig::ApproveSafeAndBlackboard => {
                            live_guard.evaluate_safe_and_blackboard(&view)
                        }
                        AcpPermissionPolicyConfig::ApproveBlackboardAndWorkspace => {
                            live_guard.evaluate_blackboard_and_workspace(&view)
                        }
                        AcpPermissionPolicyConfig::DelegateHitl => {
                            live_guard
                                .evaluate_delegate_hitl(view, &role, &sid, &approver)
                                .await
                        }
                    }
                })
            }))
        } else {
            match fallback_policy {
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

        if let Some(observer) = &self.live_runtime.event_observer {
            cfg = cfg.with_event_observer(Arc::clone(observer));
        }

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
            if supports_mcp_injection
                && let Some(bridge) = &self.live_runtime.harness_mcp
            {
                cfg = cfg.with_mcp_server(bridge.acp_mcp_spec(exe, &self.role_name));
            }
        }

        // Opt-in passthrough of QioQio-managed MCP servers matching this ACP agent (`targetAgents`).
        // Strictly passed via ACP `session/new` — never modifies external agent config files.
        if supports_mcp_injection {
            let qhome = qioqio_profiles::capabilities::resolve_qioqio_home();
            let untrusted = crate::interactive::mode_switch::is_untrusted_env();
            let resolved_mcps = qioqio_profiles::capabilities::resolve_runtime_mcp_configs(
                &qhome,
                Some(&self.workspace_root),
                untrusted,
                Some(&self.adapter_name),
            );
            for srv in resolved_mcps {
                match srv.record.transport {
                    qioqio_profiles::capabilities::McpTransportKind::Stdio => {
                        if let Some(cmd) = srv.record.command.filter(|s| !s.trim().is_empty()) {
                            let spec = qioqio_adapters::AcpMcpServerSpec::new(srv.record.name, cmd)
                                .with_args(srv.record.args)
                                .with_envs(srv.env);
                            cfg = cfg.with_mcp_server(spec);
                        }
                    }
                    qioqio_profiles::capabilities::McpTransportKind::StreamableHttp => {
                        if let Some(url) = srv.record.url.filter(|s| !s.trim().is_empty()) {
                            let spec =
                                qioqio_adapters::AcpMcpServerSpec::new_http(srv.record.name, url)
                                    .with_headers(srv.headers);
                            cfg = cfg.with_mcp_server(spec);
                        }
                    }
                    qioqio_profiles::capabilities::McpTransportKind::Sse => {
                        if let Some(url) = srv.record.url.filter(|s| !s.trim().is_empty()) {
                            let spec =
                                qioqio_adapters::AcpMcpServerSpec::new_sse(srv.record.name, url)
                                    .with_headers(srv.headers);
                            cfg = cfg.with_mcp_server(spec);
                        }
                    }
                }
            }
        }

        AcpAgentAdapter::new(cfg)
    }
    fn supports_mcp_injection(&self) -> bool {
        self.resolved_binding
            .acp_template
            .as_deref()
            .and_then(|name| self.profile.acp_templates.get(name))
            .is_none_or(|tpl| tpl.supports_mcp_injection)
    }

    fn enrich_task_with_harness_mcp_context(&self, task: &mut AgentTask, ctx: &ExecutionContext) {
        if self.live_runtime.harness_mcp.is_none() || self.exe_path.is_none() || !self.supports_mcp_injection() {
            return;
        }
        let disabled = task
            .metadata
            .get("disable_mcp_injection")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            || [
                ctx.env.get(qioqio_adapters::ENV_DISABLE_MCP_INJECTION).map(String::as_str),
                self.resolved_binding
                    .env
                    .get(qioqio_adapters::ENV_DISABLE_MCP_INJECTION)
                    .map(String::as_str),
            ]
            .into_iter()
            .flatten()
            .any(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            || std::env::var(qioqio_adapters::ENV_DISABLE_MCP_INJECTION).is_ok_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
        if disabled {
            return;
        }
        let scenario_id = self
            .live_runtime
            .runtime_policy
            .as_ref()
            .map(|rp| rp.profile_snapshot().scenario.id)
            .unwrap_or_else(|| self.profile.scenario.id.clone());
        let triage_hint = if scenario_id == "minimal" {
            " Currently in `minimal` triage mode: call `switch_scenario` proactively when the task enters software development (`software-dev`), code or contract security auditing (`code-audit`), authorized cyber/pentest (`cyber`), collaborative design (`general-collab-proposal`), or web research (`research-fast`/`deep-research`)."
        } else {
            ""
        };
        let exposed = self
            .live_runtime
            .harness_mcp
            .as_ref()
            .map(|b| b.exposed_tool_names())
            .unwrap_or_default();
        let has_facts = exposed.iter().any(|t| t.starts_with("fact_"));
        let has_assets = exposed.iter().any(|t| t.starts_with("asset_"));
        let mut memory_hint = String::new();
        if has_facts {
            memory_hint.push_str(
                "\n- Fact Cloud (M15) MCP tools available on `qioqio-harness`: `fact_search`, `fact_get`, `fact_graph`, `fact_record`, `fact_revise`, `fact_feedback` (query prior cross-session knowledge before blind probes, and record verified generic mechanics).",
            );
        }
        if has_assets {
            memory_hint.push_str(
                "\n- Asset Space (M16) MCP tools available on `qioqio-harness`: `asset_search`, `asset_write` (persist structured findings, artifacts, and relationships across context rollovers).",
            );
        }
        let header = format!(
            "[QioQio Harness Context]\nActive scenario = {scenario_id}.{triage_hint}\nQioQio MCP server `qioqio-harness` exposes `switch_scenario` (hot-switch scenario & policies), `harness_status` (inspect live scenario/modules/context), and `todo` / `update_plan` (sync task progress to the user's Summary Panel for multi-step work).{memory_hint}"
        );
        if task.static_system_prefix.is_empty() {
            task.static_system_prefix = header;
        } else {
            task.static_system_prefix.push_str("\n\n");
            task.static_system_prefix.push_str(&header);
        }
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

    async fn execute(&self, mut task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        self.enrich_task_with_harness_mcp_context(&mut task, ctx);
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
            let effective_profile = self
                .live_runtime
                .runtime_policy
                .as_ref()
                .map(|rp| rp.profile_snapshot())
                .unwrap_or_else(|| self.profile.clone());
            let guard = Arc::new(
                AcpPolicyGuard::for_execution(
                    &effective_profile,
                    &ctx.workspace_root,
                    &ctx.work_dir,
                    ctx.sandbox_handle.as_ref(),
                )
                .map_err(|err| {
                    CoreError::InvalidState(format!("failed to scope ACP policy guard: {err}"))
                })?,
            );
            let built = Arc::new(self.build_adapter_with_guard(
                ctx.work_dir.clone(),
                ctx.sandbox_handle.clone(),
                guard,
            ));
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

#[allow(clippy::too_many_arguments, dead_code)]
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
    build_acp_executor_with_runtime(
        role_name,
        binding,
        profile,
        workspace_root,
        session_id,
        hitl,
        exe_path,
        bb_backend,
        bb_path,
        AcpLiveRuntime::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_room_acp_executor(
    role_name: &str,
    binding: &RoleBinding,
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_id: SessionId,
    hitl: Arc<dyn HitlApprover>,
    exe_path: Option<&Path>,
    bb_backend: BlackboardBackend,
    bb_path: &Path,
) -> Result<Arc<ScopingAcpExecutor>> {
    build_scoping_acp_executor(
        role_name,
        binding,
        profile,
        workspace_root,
        session_id,
        hitl,
        exe_path,
        bb_backend,
        bb_path,
        AcpLiveRuntime::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_acp_executor_with_runtime(
    role_name: &str,
    binding: &RoleBinding,
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_id: SessionId,
    hitl: Arc<dyn HitlApprover>,
    exe_path: Option<&Path>,
    bb_backend: BlackboardBackend,
    bb_path: &Path,
    live_runtime: AcpLiveRuntime,
) -> Result<Arc<dyn AgentExecutor>> {
    Ok(build_scoping_acp_executor(
        role_name,
        binding,
        profile,
        workspace_root,
        session_id,
        hitl,
        exe_path,
        bb_backend,
        bb_path,
        live_runtime,
    )?)
}

#[allow(clippy::too_many_arguments)]
fn build_scoping_acp_executor(
    role_name: &str,
    binding: &RoleBinding,
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_id: SessionId,
    hitl: Arc<dyn HitlApprover>,
    exe_path: Option<&Path>,
    bb_backend: BlackboardBackend,
    bb_path: &Path,
    live_runtime: AcpLiveRuntime,
) -> Result<Arc<ScopingAcpExecutor>> {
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
        workspace_root: workspace_root.to_path_buf(),
        session_id,
        hitl,
        exe_path: exe_path.map(Path::to_path_buf),
        bb_backend,
        bb_path: bb_path.to_path_buf(),
        command,
        adapter_name,
        live_runtime,
        base_adapter: placeholder_adapter,
        active,
        scoped_persistent: Arc::new(std::sync::Mutex::new(HashMap::new())),
    };
    scoping.base_adapter = Arc::new(scoping.build_adapter_with_guard(
        workspace_root.to_path_buf(),
        None,
        base_guard,
    ));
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
