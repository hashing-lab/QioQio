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
use serde_json::Value;
use tokio::sync::RwLock;

use super::config::{PLUGIN_ID, SandboxIsolationConfig};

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
