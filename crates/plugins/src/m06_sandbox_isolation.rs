use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CoreError, CoreResult, Durability, HarnessPlugin,
    HookDecision, PluginContext, PluginMetadata, RunTermination, SandboxHandle, SandboxKind,
    SandboxProvider, SandboxSpec, SessionId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    WorktreeMergeQueue,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

pub const PLUGIN_ID: &str = "m06_sandbox_isolation";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SandboxIsolationConfig {
    pub kind: SandboxKind,
    pub require_sandbox: bool,
    pub strict_kind_match: bool,
    pub writable_paths: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    pub network_allowed: bool,
    pub docker_image: Option<String>,
    pub env_allowlist: Vec<String>,
    pub read_only_rootfs: bool,
    pub cpu_limit: Option<f32>,
    pub memory_limit_mb: Option<u64>,
    pub target_branch: String,
    pub auto_merge_on_success: bool,
    pub teardown_on_exit: bool,
    #[serde(default = "default_true")]
    pub teardown_on_drop: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SandboxIsolationConfig {
    fn default() -> Self {
        Self {
            kind: SandboxKind::Local,
            require_sandbox: true,
            strict_kind_match: true,
            writable_paths: Vec::new(),
            denied_paths: vec![PathBuf::from(".env")],
            network_allowed: false,
            docker_image: None,
            env_allowlist: vec![
                "PATH".to_owned(),
                "HOME".to_owned(),
                "TERM".to_owned(),
                "LANG".to_owned(),
                "RUST_BACKTRACE".to_owned(),
            ],
            read_only_rootfs: false,
            cpu_limit: None,
            memory_limit_mb: None,
            target_branch: "main".to_owned(),
            auto_merge_on_success: true,
            teardown_on_exit: true,
            teardown_on_drop: true,
        }
    }
}

type ActiveSandboxEntry = (Arc<dyn SandboxProvider>, SandboxHandle);
type ActiveSandboxHandles = RwLock<BTreeMap<SessionId, ActiveSandboxEntry>>;

pub struct SandboxIsolationPlugin {
    meta: PluginMetadata,
    config: SandboxIsolationConfig,
    provider: Option<Arc<dyn SandboxProvider>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    active_handles: ActiveSandboxHandles,
}

impl SandboxIsolationPlugin {
    pub fn new(
        config: SandboxIsolationConfig,
        provider: Option<Arc<dyn SandboxProvider>>,
        merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    ) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "sandbox_isolation".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Fail-closed SandboxProvider provisioning in before_agent, WorktreeMergeQueue conflict/merge handling, and guaranteed teardown in after_agent.".to_owned(),
            },
            config,
            provider,
            merge_queue,
            active_handles: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn config(&self) -> &SandboxIsolationConfig {
        &self.config
    }

    pub async fn cleanup_session(&self, session_id: &SessionId) -> CoreResult<bool> {
        let removed = {
            let mut guard = self.active_handles.write().await;
            guard.remove(session_id)
        };
        let Some((provider, handle)) = removed else {
            return Ok(false);
        };
        provider.teardown(&handle).await?;
        Ok(true)
    }

    pub async fn cleanup_all_active(&self) -> CoreResult<usize> {
        let entries: Vec<(SessionId, ActiveSandboxEntry)> = {
            let mut guard = self.active_handles.write().await;
            std::mem::take(&mut *guard).into_iter().collect()
        };
        let mut torn_down = 0usize;
        let mut first_err: Option<CoreError> = None;
        for (session_id, (provider, handle)) in entries {
            match provider.teardown(&handle).await {
                Ok(()) => torn_down += 1,
                Err(err) => {
                    tracing::warn!(
                        session_id = %session_id,
                        sandbox_id = %handle.id,
                        error = %err,
                        "failed to teardown sandbox during cleanup_all_active"
                    );
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(torn_down)
    }
}

impl Drop for SandboxIsolationPlugin {
    fn drop(&mut self) {
        if !self.config.teardown_on_drop {
            return;
        }
        let active = std::mem::take(self.active_handles.get_mut());
        if active.is_empty() {
            return;
        }
        tracing::warn!(
            count = active.len(),
            "SandboxIsolationPlugin dropped with active sandbox handle(s); spawning best-effort teardown"
        );
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            for (session_id, (provider, handle)) in active {
                rt.spawn(async move {
                    if let Err(err) = provider.teardown(&handle).await {
                        tracing::warn!(
                            session_id = %session_id,
                            sandbox_id = %handle.id,
                            error = %err,
                            "best-effort sandbox teardown on Drop failed"
                        );
                    }
                });
            }
        } else {
            tracing::warn!(
                count = active.len(),
                "no active Tokio runtime during SandboxIsolationPlugin Drop; cannot spawn async sandbox teardown"
            );
        }
    }
}

fn references_docker_sock(path: &Path) -> bool {
    path.to_string_lossy().contains("docker.sock")
}

fn extract_candidate_paths(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["path", "file_path", "target", "cwd", "dir", "file"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            out.push(s.to_owned());
        }
    }
    out
}

fn is_denied_path(raw: &str, denied: &[PathBuf]) -> bool {
    let p = Path::new(raw);
    for d in denied {
        if p == d
            || p.ends_with(d)
            || p.file_name().is_some_and(|f| f == d.as_os_str())
        {
            return true;
        }
    }
    false
}

fn lexical_normalize_under(base: &Path, rule: &Path) -> PathBuf {
    let joined = if rule.is_absolute() {
        rule.to_path_buf()
    } else {
        base.join(rule)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::Prefix(p) => out.push(p.as_os_str()),
            std::path::Component::RootDir => out.push(std::path::Component::RootDir.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(s) => out.push(s),
        }
    }
    std::fs::canonicalize(&out).unwrap_or(out)
}

fn writable_paths_cover_workspace(
    writable_paths: &[PathBuf],
    workspace_root: &Path,
    work_dir: &Path,
) -> bool {
    let canon_ws = std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let canon_wd = std::fs::canonicalize(work_dir).unwrap_or_else(|_| canon_ws.clone());
    writable_paths.iter().any(|wp| {
        if wp == Path::new(".") {
            return true;
        }
        let norm_ws = lexical_normalize_under(&canon_ws, wp);
        let norm_wd = lexical_normalize_under(&canon_wd, wp);
        canon_ws.starts_with(&norm_ws) || canon_wd.starts_with(&norm_wd)
    })
}

#[async_trait]
impl HarnessPlugin for SandboxIsolationPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let resolved_provider = self.provider.as_ref().or(ctx.sandbox.as_ref()).cloned();

        let Some(provider) = resolved_provider else {
            if self.config.require_sandbox {
                return Ok(HookDecision::Block {
                    reason: "fail-closed: SandboxProvider required but none bound".to_owned(),
                });
            }
            return Ok(HookDecision::Continue);
        };

        let actual_kind = provider.kind();
        if self.config.strict_kind_match && actual_kind != self.config.kind {
            return Ok(HookDecision::Block {
                reason: format!(
                    "fail-closed: expected sandbox kind {:?}, got {:?}",
                    self.config.kind, actual_kind
                ),
            });
        }

        if actual_kind == SandboxKind::Docker {
            if self
                .config
                .docker_image
                .as_deref()
                .is_none_or(|img| img.trim().is_empty())
            {
                return Ok(HookDecision::Block {
                    reason: "fail-closed: Docker sandbox requires non-empty docker_image"
                        .to_owned(),
                });
            }
            if self
                .config
                .writable_paths
                .iter()
                .any(|p| references_docker_sock(p))
                || start
                    .env
                    .iter()
                    .any(|(k, v)| k.contains("DOCKER_HOST") || v.contains("docker.sock"))
            {
                return Ok(HookDecision::Block {
                    reason: "fail-closed: mounting or referencing docker.sock is forbidden"
                        .to_owned(),
                });
            }
        }

        let writable_paths = if self.config.writable_paths.is_empty() && !self.config.read_only_rootfs {
            vec![ctx.workspace_root.clone()]
        } else {
            self.config.writable_paths.clone()
        };

        let filtered_env: BTreeMap<String, String> = if self.config.env_allowlist.is_empty() {
            start.env.clone()
        } else {
            start
                .env
                .iter()
                .filter(|(k, _)| self.config.env_allowlist.iter().any(|allow| allow == *k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        start.env = filtered_env.clone();

        let spec = SandboxSpec {
            kind: actual_kind,
            workspace_root: ctx.workspace_root.clone(),
            writable_paths,
            denied_paths: self.config.denied_paths.clone(),
            network_allowed: self.config.network_allowed,
            docker_image: self.config.docker_image.clone(),
            env: filtered_env,
            env_allowlist: self.config.env_allowlist.clone(),
            read_only_rootfs: self.config.read_only_rootfs,
            cpu_limit: self.config.cpu_limit,
            memory_limit_mb: self.config.memory_limit_mb,
        };

        let handle = match provider.provision(&spec).await {
            Ok(h) => h,
            Err(err) => {
                return Ok(HookDecision::Block {
                    reason: format!("fail-closed: sandbox provision failed: {err}"),
                });
            }
        };

        {
            let mut guard = self.active_handles.write().await;
            guard.insert(
                ctx.session_id.clone(),
                (Arc::clone(&provider), handle.clone()),
            );
        }

        start.work_dir = handle.work_dir.clone();
        start
            .env
            .insert("QIOQIO_SANDBOX_ID".to_owned(), handle.id.clone());
        start.env.insert(
            "QIOQIO_SANDBOX_KIND".to_owned(),
            format!("{:?}", handle.kind).to_lowercase(),
        );
        start.sandbox_handle = Some(handle);

        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if self.config.require_sandbox && tool_ctx.sandbox_handle.is_none() {
            let has_cached = self.active_handles.read().await.contains_key(&ctx.session_id);
            if !has_cached {
                return Err(CoreError::Sandbox(
                    "fail-closed: missing active sandbox handle".to_owned(),
                ));
            }
        }

        for candidate in extract_candidate_paths(&call.arguments) {
            if is_denied_path(&candidate, &self.config.denied_paths) {
                return Err(CoreError::SafetyViolation(format!(
                    "sandbox denied access to protected path '{candidate}'"
                )));
            }
        }

        if self.config.read_only_rootfs
            && self.config.writable_paths.is_empty()
            && matches!(
                call.name.as_str(),
                "write" | "hashline_edit" | "apply_patch" | "bash_pty"
            )
        {
            return Err(CoreError::SafetyViolation(format!(
                "sandbox policy forbids '{}' because read_only_rootfs=true and writable_paths is empty",
                call.name
            )));
        }

        if call.name == "bash_pty"
            && !self.config.writable_paths.is_empty()
            && !writable_paths_cover_workspace(
                &self.config.writable_paths,
                &ctx.workspace_root,
                &tool_ctx.work_dir,
            )
            && matches!(
                self.config.kind,
                SandboxKind::Local | SandboxKind::GitWorktree | SandboxKind::Docker
            )
        {
            return Err(CoreError::SafetyViolation(format!(
                "sandbox policy forbids 'bash_pty' in {:?} mode when writable_paths does not cover full workspace",
                self.config.kind
            )));
        }

        next.call(call).await
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let cached = {
            let mut guard = self.active_handles.write().await;
            guard.remove(&ctx.session_id)
        };

        let resolved = cached.or_else(|| {
            ctx.sandbox
                .as_ref()
                .zip(ctx.sandbox_handle.as_ref())
                .map(|(p, h)| (Arc::clone(p), h.clone()))
        });

        let Some((provider, handle)) = resolved else {
            return Ok(());
        };

        let mut merge_err: Option<CoreError> = None;

        if handle.kind == SandboxKind::GitWorktree
            && self.config.auto_merge_on_success
            && outcome.verified
            && let Some(mq) = &self.merge_queue
        {
            match mq.detect_conflicts(&handle, &self.config.target_branch).await {
                Ok(report) if report.has_conflicts => {
                    outcome.verified = false;
                    outcome.termination = RunTermination::Blocked {
                        reason: format!(
                            "worktree merge conflict on {}: {:?}",
                            self.config.target_branch, report.conflicting_files
                        ),
                    };
                }
                Ok(_) => {
                    match mq
                        .enqueue_rebase_merge(&handle, &self.config.target_branch)
                        .await
                    {
                        Ok(merge) if !merge.merged => {
                            outcome.verified = false;
                            outcome.termination = RunTermination::Blocked {
                                reason: merge.message,
                            };
                        }
                        Ok(_) => {}
                        Err(err) => {
                            outcome.verified = false;
                            outcome.termination = RunTermination::Blocked {
                                reason: err.to_string(),
                            };
                            merge_err = Some(err);
                        }
                    }
                }
                Err(err) => {
                    outcome.verified = false;
                    outcome.termination = RunTermination::Blocked {
                        reason: err.to_string(),
                    };
                    merge_err = Some(err);
                }
            }
        }

        if self.config.teardown_on_exit {
            provider.teardown(&handle).await?;
        }

        if let Some(err) = merge_err {
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentId, AgentTask, BudgetLimits, ConflictReport, DefaultSessionState, ExecOutput,
        ExecRequest, ExecutionContext, FinishReason, HarnessEngine, InMemoryBlackboardStore,
        InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, MergeOutcome, PluginManager,
        SessionState, TokenUsage, Tool, ToolCallId, ToolRegistry, ToolSpec,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, RwLock as StdRwLock};
    use tempfile::TempDir;

    struct MockSandbox {
        kind: SandboxKind,
        work_dir: PathBuf,
        fail_provision: bool,
        provision_calls: AtomicUsize,
        teardown_calls: AtomicUsize,
    }

    #[async_trait]
    impl SandboxProvider for MockSandbox {
        fn kind(&self) -> SandboxKind {
            self.kind
        }

        async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
            self.provision_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_provision {
                return Err(CoreError::Sandbox("provision denied".to_owned()));
            }
            Ok(SandboxHandle {
                id: "sb-mock-1".to_owned(),
                kind: spec.kind,
                workspace_root: spec.workspace_root.clone(),
                work_dir: self.work_dir.clone(),
                branch: Some("agent/work".to_owned()),
                container_id: None,
                writable_paths: spec.writable_paths.clone(),
                denied_paths: spec.denied_paths.clone(),
                network_allowed: spec.network_allowed,
                metadata: BTreeMap::new(),
            })
        }

        async fn exec(&self, _handle: &SandboxHandle, _req: ExecRequest) -> CoreResult<ExecOutput> {
            Ok(ExecOutput {
                exit_code: 0,
                stdout: "ok".to_owned(),
                stderr: String::new(),
                duration_ms: 1,
                timed_out: false,
                truncated: false,
            })
        }

        async fn teardown(&self, _handle: &SandboxHandle) -> CoreResult<()> {
            self.teardown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct MockMergeQueue {
        has_conflicts: bool,
        merge_called: AtomicBool,
    }

    #[async_trait]
    impl WorktreeMergeQueue for MockMergeQueue {
        async fn enqueue_rebase_merge(
            &self,
            handle: &SandboxHandle,
            target_branch: &str,
        ) -> CoreResult<MergeOutcome> {
            self.merge_called.store(true, Ordering::SeqCst);
            Ok(MergeOutcome {
                merged: !self.has_conflicts,
                source_branch: handle.branch.clone().unwrap_or_default(),
                target_branch: target_branch.to_owned(),
                merge_commit: Some("abc123".to_owned()),
                conflict_report: None,
                message: "merged".to_owned(),
            })
        }

        async fn detect_conflicts(
            &self,
            handle: &SandboxHandle,
            target_branch: &str,
        ) -> CoreResult<ConflictReport> {
            Ok(ConflictReport {
                source_branch: handle.branch.clone().unwrap_or_default(),
                target_branch: target_branch.to_owned(),
                conflicting_files: if self.has_conflicts {
                    vec![PathBuf::from("src/lib.rs")]
                } else {
                    Vec::new()
                },
                has_conflicts: self.has_conflicts,
                details: None,
            })
        }
    }

    struct InspectTool {
        observed_work_dir: Mutex<Option<PathBuf>>,
        observed_sandbox_id: Mutex<Option<String>>,
    }

    #[async_trait]
    impl Tool for InspectTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("inspect_ctx", "Inspects ToolContext", BTreeMap::new())
        }

        async fn execute(&self, _args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            *self.observed_work_dir.lock().unwrap() = Some(ctx.work_dir.clone());
            *self.observed_sandbox_id.lock().unwrap() =
                ctx.sandbox_handle.as_ref().map(|h| h.id.clone());
            Ok(ToolOutput::ok("ok"))
        }
    }

    struct CallInspectOnceLlm {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for CallInspectOnceLlm {
        fn provider_id(&self) -> &str {
            "inspect-llm"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(LlmResponse {
                    model: request.model,
                    content: "inspecting".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c1"),
                        "inspect_ctx",
                        serde_json::json!({}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                })
            } else {
                Ok(LlmResponse {
                    model: request.model,
                    content: "done".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }
    }

    fn base_exec_ctx(ws: &Path) -> ExecutionContext {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            workspace_root: ws.to_path_buf(),
            work_dir: ws.to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::from([
                ("PATH".to_owned(), "/usr/bin".to_owned()),
                ("SECRET_TOKEN".to_owned(), "leak".to_owned()),
            ]),
            cancel_rx: None,
        }
    }

    #[tokio::test]
    async fn m06_fail_closed_when_missing_or_docker_sock_mounted() {
        let dir = TempDir::new().unwrap();
        let plugin = Arc::new(SandboxIsolationPlugin::new(
            SandboxIsolationConfig::default(),
            None,
            None,
        ));
        let pm = Arc::new(PluginManager::new(2));
        let mut reg = ToolRegistry::new();
        pm.mount(plugin, &mut reg).unwrap();

        let engine = HarnessEngine::with_default_dispatcher(
            Arc::new(CallInspectOnceLlm {
                step: AtomicUsize::new(0),
            }),
            pm,
            Arc::new(StdRwLock::new(reg)),
        );
        let ctx = base_exec_ctx(dir.path());
        let task = AgentTask {
            task_id: qioqio_core::TaskId::new(),
            prompt: "go".to_owned(),
            role: "dev".to_owned(),
            static_system_prefix: "SYS".to_owned(),
            model: "m".to_owned(),
            budget: BudgetLimits::default(),
            metadata: BTreeMap::new(),
        };
        let err = engine.run(task, &ctx).await.unwrap_err();
        assert!(matches!(err, CoreError::HookBlocked { .. }));

        // Docker socket mount rejected
        let sb = Arc::new(MockSandbox {
            kind: SandboxKind::Docker,
            work_dir: dir.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        let docker_cfg = SandboxIsolationConfig {
            kind: SandboxKind::Docker,
            docker_image: Some("alpine:3.20".to_owned()),
            writable_paths: vec![PathBuf::from("/var/run/docker.sock")],
            ..Default::default()
        };
        let docker_plugin = Arc::new(SandboxIsolationPlugin::new(docker_cfg, Some(sb), None));
        let pm2 = Arc::new(PluginManager::new(2));
        let mut reg2 = ToolRegistry::new();
        pm2.mount(docker_plugin, &mut reg2).unwrap();
        let engine2 = HarnessEngine::with_default_dispatcher(
            Arc::new(CallInspectOnceLlm {
                step: AtomicUsize::new(0),
            }),
            pm2,
            Arc::new(StdRwLock::new(reg2)),
        );
        let err2 = engine2
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "go".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &base_exec_ctx(dir.path()),
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, CoreError::HookBlocked { .. }));
    }

    #[tokio::test]
    async fn m06_worktree_merge_and_conflict_always_teardown() {
        let ws = TempDir::new().unwrap();
        let wt = TempDir::new().unwrap();

        // Happy path: provision -> tool sees worktree work_dir -> merge -> teardown
        let sb_ok = Arc::new(MockSandbox {
            kind: SandboxKind::GitWorktree,
            work_dir: wt.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        let mq_ok = Arc::new(MockMergeQueue {
            has_conflicts: false,
            merge_called: AtomicBool::new(false),
        });
        let cfg = SandboxIsolationConfig {
            kind: SandboxKind::GitWorktree,
            ..Default::default()
        };
        let plugin_ok = Arc::new(SandboxIsolationPlugin::new(
            cfg.clone(),
            Some(sb_ok.clone()),
            Some(mq_ok.clone()),
        ));
        let inspect = Arc::new(InspectTool {
            observed_work_dir: Mutex::new(None),
            observed_sandbox_id: Mutex::new(None),
        });
        let mut reg = ToolRegistry::new();
        reg.register_builtin(inspect.clone()).unwrap();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin_ok, &mut reg).unwrap();
        let engine = HarnessEngine::with_default_dispatcher(
            Arc::new(CallInspectOnceLlm {
                step: AtomicUsize::new(0),
            }),
            pm,
            Arc::new(StdRwLock::new(reg)),
        );

        let ctx_ok = base_exec_ctx(ws.path());
        let outcome = engine
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "work".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx_ok,
            )
            .await
            .unwrap();
        assert!(outcome.verified);
        assert_eq!(
            ctx_ok.session.status().await,
            qioqio_core::SessionStatus::Completed
        );
        assert_eq!(
            *inspect.observed_work_dir.lock().unwrap(),
            Some(wt.path().to_path_buf())
        );
        assert_eq!(
            *inspect.observed_sandbox_id.lock().unwrap(),
            Some("sb-mock-1".to_owned())
        );
        assert!(mq_ok.merge_called.load(Ordering::SeqCst));
        assert_eq!(sb_ok.teardown_calls.load(Ordering::SeqCst), 1);

        // Conflict path: verified = false, Blocked, session status = Failed, AND teardown still executes
        let sb_conf = Arc::new(MockSandbox {
            kind: SandboxKind::GitWorktree,
            work_dir: wt.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        let mq_conf = Arc::new(MockMergeQueue {
            has_conflicts: true,
            merge_called: AtomicBool::new(false),
        });
        let plugin_conf = Arc::new(SandboxIsolationPlugin::new(
            cfg,
            Some(sb_conf.clone()),
            Some(mq_conf.clone()),
        ));
        let mut reg2 = ToolRegistry::new();
        reg2.register_builtin(Arc::new(InspectTool {
            observed_work_dir: Mutex::new(None),
            observed_sandbox_id: Mutex::new(None),
        }))
        .unwrap();
        let pm2 = Arc::new(PluginManager::new(2));
        pm2.mount(plugin_conf, &mut reg2).unwrap();
        let engine2 = HarnessEngine::with_default_dispatcher(
            Arc::new(CallInspectOnceLlm {
                step: AtomicUsize::new(0),
            }),
            pm2,
            Arc::new(StdRwLock::new(reg2)),
        );

        let ctx_conf = base_exec_ctx(ws.path());
        let outcome2 = engine2
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "work".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx_conf,
            )
            .await
            .unwrap();
        assert!(!outcome2.verified);
        assert!(matches!(
            outcome2.termination,
            RunTermination::Blocked { .. }
        ));
        assert_eq!(
            ctx_conf.session.status().await,
            qioqio_core::SessionStatus::Failed
        );
        assert!(!mq_conf.merge_called.load(Ordering::SeqCst));
        assert_eq!(sb_conf.teardown_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn m06_cleanup_session_and_all_active_on_mid_run_error() {
        struct ErroringLlm;
        #[async_trait]
        impl LlmProvider for ErroringLlm {
            fn provider_id(&self) -> &str {
                "err-llm"
            }
            async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
                Err(CoreError::Model("simulated mid-run failure".to_owned()))
            }
        }

        let ws = TempDir::new().unwrap();
        let sb = Arc::new(MockSandbox {
            kind: SandboxKind::Local,
            work_dir: ws.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        let plugin = Arc::new(SandboxIsolationPlugin::new(
            SandboxIsolationConfig::default(),
            Some(sb.clone()),
            None,
        ));
        let pm = Arc::new(PluginManager::new(2));
        let mut reg = ToolRegistry::new();
        pm.mount(Arc::clone(&plugin) as Arc<dyn HarnessPlugin>, &mut reg)
            .unwrap();

        let engine = HarnessEngine::with_default_dispatcher(
            Arc::new(ErroringLlm),
            pm,
            Arc::new(StdRwLock::new(reg)),
        );

        let ctx1 = base_exec_ctx(ws.path());
        let err1 = engine
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "fail".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx1,
            )
            .await
            .unwrap_err();
        assert!(matches!(err1, CoreError::Model(_)));
        // qioqio-core now dispatches after_agent on Err, so engine.run tears down immediately
        assert_eq!(sb.provision_calls.load(Ordering::SeqCst), 1);
        assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 1);
        assert!(!plugin.cleanup_session(&ctx1.session_id).await.unwrap());

        // cleanup_session and cleanup_all_active tear down handles when before_agent ran without after_agent
        let ctx2 = base_exec_ctx(ws.path());
        let ctx3 = base_exec_ctx(ws.path());
        let ctx4 = base_exec_ctx(ws.path());
        for ctx in [&ctx2, &ctx3, &ctx4] {
            let pctx = PluginContext {
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                executor_kind: qioqio_core::ExecutorKind::Native,
                workspace_root: ws.path().to_path_buf(),
                work_dir: ws.path().to_path_buf(),
                session: Arc::clone(&ctx.session),
                event_log: Arc::clone(&ctx.event_log),
                blackboard: Arc::clone(&ctx.blackboard),
                sandbox: None,
                sandbox_handle: None,
                metadata: BTreeMap::new(),
            };
            let mut start = AgentStartContext {
                static_system_prefix: "SYS".to_owned(),
                work_dir: ws.path().to_path_buf(),
                env: BTreeMap::new(),
                sandbox_handle: None,
                metadata: BTreeMap::new(),
            };
            assert!(matches!(
                plugin.before_agent(&pctx, &mut start).await.unwrap(),
                HookDecision::Continue
            ));
        }
        assert!(plugin.cleanup_session(&ctx2.session_id).await.unwrap());
        assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 2);
        assert!(!plugin.cleanup_session(&ctx2.session_id).await.unwrap());
        assert_eq!(plugin.cleanup_all_active().await.unwrap(), 2);
        assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 4);
        assert_eq!(plugin.cleanup_all_active().await.unwrap(), 0);

        // Best-effort Drop cleanup spawns teardown when plugin is dropped with an active handle
        let sb_drop = Arc::new(MockSandbox {
            kind: SandboxKind::Local,
            work_dir: ws.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        {
            let drop_plugin = Arc::new(SandboxIsolationPlugin::new(
                SandboxIsolationConfig::default(),
                Some(sb_drop.clone()),
                None,
            ));
            let ctx_drop = base_exec_ctx(ws.path());
            let pctx_drop = PluginContext {
                session_id: ctx_drop.session_id.clone(),
                agent_id: ctx_drop.agent_id.clone(),
                executor_kind: qioqio_core::ExecutorKind::Native,
                workspace_root: ws.path().to_path_buf(),
                work_dir: ws.path().to_path_buf(),
                session: Arc::clone(&ctx_drop.session),
                event_log: Arc::clone(&ctx_drop.event_log),
                blackboard: Arc::clone(&ctx_drop.blackboard),
                sandbox: None,
                sandbox_handle: None,
                metadata: BTreeMap::new(),
            };
            let mut start_drop = AgentStartContext {
                static_system_prefix: "SYS".to_owned(),
                work_dir: ws.path().to_path_buf(),
                env: BTreeMap::new(),
                sandbox_handle: None,
                metadata: BTreeMap::new(),
            };
            let _ = drop_plugin
                .before_agent(&pctx_drop, &mut start_drop)
                .await
                .unwrap();
        }
        tokio::task::yield_now().await;
        assert_eq!(sb_drop.teardown_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn m06_git_worktree_tears_down_without_merging_on_engine_error() {
        struct ErroringLlm;
        #[async_trait]
        impl LlmProvider for ErroringLlm {
            fn provider_id(&self) -> &str {
                "err-llm"
            }
            async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
                Err(CoreError::SafetyViolation(
                    "simulated tool safety violation".to_owned(),
                ))
            }
        }

        let ws = TempDir::new().unwrap();
        let sb = Arc::new(MockSandbox {
            kind: SandboxKind::GitWorktree,
            work_dir: ws.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        let mq = Arc::new(MockMergeQueue {
            has_conflicts: false,
            merge_called: AtomicBool::new(false),
        });
        let plugin = Arc::new(SandboxIsolationPlugin::new(
            SandboxIsolationConfig {
                kind: SandboxKind::GitWorktree,
                auto_merge_on_success: true,
                ..Default::default()
            },
            Some(sb.clone()),
            Some(mq.clone()),
        ));
        let pm = Arc::new(PluginManager::new(2));
        let mut reg = ToolRegistry::new();
        pm.mount(Arc::clone(&plugin) as Arc<dyn HarnessPlugin>, &mut reg)
            .unwrap();

        let engine = HarnessEngine::with_default_dispatcher(
            Arc::new(ErroringLlm),
            pm,
            Arc::new(StdRwLock::new(reg)),
        );
        let ctx = base_exec_ctx(ws.path());
        let err = engine
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "fail".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::SafetyViolation(_)));
        assert!(!mq.merge_called.load(Ordering::SeqCst));
        assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 1);
        assert!(!plugin.cleanup_session(&ctx.session_id).await.unwrap());
    }

    #[tokio::test]
    async fn m06_read_only_rootfs_with_empty_writable_paths_preserves_empty_and_blocks_mutations() {
        let ws = TempDir::new().unwrap();
        let sb = Arc::new(MockSandbox {
            kind: SandboxKind::Local,
            work_dir: ws.path().to_path_buf(),
            fail_provision: false,
            provision_calls: AtomicUsize::new(0),
            teardown_calls: AtomicUsize::new(0),
        });
        let cfg = SandboxIsolationConfig {
            kind: SandboxKind::Local,
            read_only_rootfs: true,
            writable_paths: Vec::new(),
            ..Default::default()
        };
        let plugin = Arc::new(SandboxIsolationPlugin::new(cfg, Some(sb), None));

        let ctx = base_exec_ctx(ws.path());
        let pctx = PluginContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: ws.path().to_path_buf(),
            work_dir: ws.path().to_path_buf(),
            session: Arc::clone(&ctx.session),
            event_log: Arc::clone(&ctx.event_log),
            blackboard: Arc::clone(&ctx.blackboard),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let mut start = AgentStartContext {
            static_system_prefix: "SYS".to_owned(),
            work_dir: ws.path().to_path_buf(),
            env: BTreeMap::new(),
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let decision = plugin.before_agent(&pctx, &mut start).await.unwrap();
        assert!(matches!(decision, HookDecision::Continue));
        let handle = start.sandbox_handle.expect("sandbox handle provisioned");
        assert!(
            handle.writable_paths.is_empty(),
            "writable_paths must stay empty when read_only_rootfs=true"
        );

        let mut reg = ToolRegistry::new();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin, &mut reg).unwrap();

        let tool_ctx = ToolContext::new(
            ctx.session_id.clone(),
            ctx.agent_id.clone(),
            ws.path().to_path_buf(),
        )
        .with_sandbox_handle(handle);

        for blocked in ["write", "hashline_edit", "apply_patch", "bash_pty"] {
            let call = ToolCallSpec::new(
                ToolCallId::from_string(format!("c-{blocked}")),
                blocked,
                serde_json::json!({"path": "mutated.txt", "command": "touch x"}),
            );
            let err = pm
                .dispatch_tool_call(&pctx, &tool_ctx, call, |_| {
                    Box::pin(async { Ok(ToolOutput::ok("should not run")) })
                })
                .await
                .unwrap_err();
            assert!(
                matches!(err, CoreError::SafetyViolation(_)),
                "expected SafetyViolation for '{blocked}', got {err:?}"
            );
        }

        let read_call = ToolCallSpec::new(
            ToolCallId::from_string("c-read"),
            "read",
            serde_json::json!({"path": "ok.txt"}),
        );
        let read_out = pm
            .dispatch_tool_call(&pctx, &tool_ctx, read_call, |_| {
                Box::pin(async { Ok(ToolOutput::ok("read-ok")) })
            })
            .await
            .unwrap();
        assert_eq!(read_out.content, "read-ok");
    }
}
