use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CoreError, CoreResult, Durability, HarnessPlugin,
    HookDecision, PluginContext, PluginMetadata, RunTermination, SandboxHandle, SandboxKind,
    SandboxProvider, SandboxSpec, SessionId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    WorktreeMergeQueue,
};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use qioqio_sandbox::{
    SandboxMode, clear_session_roots, credential_deny_read_paths, grant_session_root,
    guard_deny_write_paths, lookup_session_roots, poisoning_protected_write_paths,
    revoke_session_root,
};
use tokio::sync::RwLock as AsyncRwLock;

use super::config::{
    PLUGIN_ID, RiskTier, SandboxFallbackPolicy, SandboxIsolationConfig, SandboxRuntimeState,
    SandboxStatus, home_dir,
};
use super::denylist::{
    expand_tilde, extract_candidate_paths, is_denied_path, lexical_normalize_under,
    metadata_target_in_args, path_is_under, resolve_candidate, system_deny_write_roots,
};
use crate::m10_safety_guard::HitlApprover;

pub(super) type ActiveSandboxEntry = (Arc<dyn SandboxProvider>, SandboxHandle);
pub(super) type ActiveSandboxHandles = AsyncRwLock<BTreeMap<SessionId, ActiveSandboxEntry>>;

/// Structured write tools whose path arguments are subject to the guard escalation
/// flow. `bash_pty` writes are opaque and stay OS-enforced.
const WRITE_INTENT_TOOLS: [&str; 4] = ["write", "edit", "apply_patch", "mux_session"];

struct OnceGrants<'a> {
    runtime: &'a RwLock<SandboxRuntimeState>,
    handle_id: String,
    roots: Vec<PathBuf>,
}

impl Drop for OnceGrants<'_> {
    fn drop(&mut self) {
        for root in &self.roots {
            if self.handle_id.is_empty() {
                if let Ok(mut runtime) = self.runtime.write() {
                    runtime.session_allowed_paths.remove(root);
                }
            } else {
                revoke_session_root(&self.handle_id, root);
            }
        }
    }
}

pub struct SandboxIsolationPlugin {
    meta: PluginMetadata,
    pub(super) config: SandboxIsolationConfig,
    provider: Option<Arc<dyn SandboxProvider>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    active_handles: ActiveSandboxHandles,
    pub(super) hitl: Option<Arc<dyn HitlApprover>>,
    pub(super) runtime: Arc<RwLock<SandboxRuntimeState>>,
}

impl SandboxIsolationPlugin {
    pub fn new(
        config: SandboxIsolationConfig,
        provider: Option<Arc<dyn SandboxProvider>>,
        merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    ) -> Self {
        let runtime_mode = config.mode;
        let cross_prompt = config.cross_workspace_write_prompt;
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "sandbox_isolation".to_owned(),
                version: "0.3.0".to_owned(),
                durability: Durability::Substrate,
                description: "Mode-tiered sandbox isolation: denylist-only default guard \
                              (zero-allowlist + tiered HITL approval), fail-closed \
                              strict_untrusted, or off; guaranteed teardown in after_agent."
                    .to_owned(),
            },
            config,
            provider,
            merge_queue,
            active_handles: AsyncRwLock::new(BTreeMap::new()),
            hitl: None,
            runtime: Arc::new(RwLock::new(SandboxRuntimeState {
                cross_workspace_write_prompt: cross_prompt,
                ..SandboxRuntimeState::new(runtime_mode)
            })),
        }
    }

    /// Attaches the interactive HITL approver, enabling the Block-to-HITL escalation flow.
    #[must_use]
    pub fn with_hitl(mut self, hitl: Arc<dyn HitlApprover>) -> Self {
        self.set_hitl(hitl);
        self
    }

    /// Mutable variant used by wrapper plugins that cannot move the inner instance.
    pub fn set_hitl(&mut self, hitl: Arc<dyn HitlApprover>) {
        self.hitl = Some(hitl);
        self.config.escalation_enabled = true;
    }

    pub fn config(&self) -> &SandboxIsolationConfig {
        &self.config
    }

    pub fn runtime(&self) -> Arc<RwLock<SandboxRuntimeState>> {
        Arc::clone(&self.runtime)
    }

    /// Hot-switches the enforcement tier for the remainder of the session (`/sandbox`).
    /// Switching into `strict_untrusted` revokes all session write grants.
    pub fn set_mode(&self, mode: SandboxMode) -> SandboxStatus {
        let prior_mode = self
            .runtime
            .read()
            .map(|r| r.mode)
            .unwrap_or(self.config.mode);
        if prior_mode != mode && matches!(mode, SandboxMode::StrictUntrusted) {
            let handles: Vec<String> = self
                .active_handles
                .try_read()
                .map(|g| g.values().map(|(_, h)| h.id.clone()).collect())
                .unwrap_or_default();
            for id in handles {
                clear_session_roots(&id);
            }
        }
        if let Ok(mut rt) = self.runtime.write() {
            rt.mode = mode;
            if matches!(mode, SandboxMode::StrictUntrusted) {
                rt.session_allowed_paths.clear();
                rt.session_metadata_bypass.clear();
            }
            if matches!(mode, SandboxMode::Off) {
                rt.backend = "off".to_owned();
            } else if rt.backend == "off" {
                rt.backend = "pending".to_owned();
            }
        }
        self.sandbox_status()
    }

    /// Toggles the cross-workspace write reminder live (`/sandbox cross-warn on|off`).
    pub fn set_cross_workspace_write_prompt(&self, enabled: bool) -> SandboxStatus {
        if let Ok(mut rt) = self.runtime.write() {
            rt.cross_workspace_write_prompt = enabled;
        }
        self.sandbox_status()
    }

    /// Adds an external directory to the session runtime whitelist (`/sandbox allow`).
    /// Grants become effective for the active OS sandbox handle(s) immediately.
    pub fn allow_session_path(&self, raw: &Path) -> CoreResult<PathBuf> {
        let expanded = expand_tilde(raw);
        let handles: Vec<String> = self
            .active_handles
            .try_read()
            .map(|g| g.values().map(|(_, h)| h.id.clone()).collect())
            .unwrap_or_default();
        let canon = if let Some(first) = handles.first() {
            grant_session_root(first, &expanded)
        } else {
            std::fs::canonicalize(&expanded).unwrap_or(expanded.clone())
        };
        for id in handles.iter().skip(1) {
            grant_session_root(id, &canon);
        }
        if let Ok(mut rt) = self.runtime.write() {
            rt.session_allowed_paths.insert(canon.clone());
        }
        Ok(canon)
    }

    /// Snapshot for `/sandbox` display and the HUD badge.
    pub fn sandbox_status(&self) -> SandboxStatus {
        match self.runtime.read() {
            Ok(rt) => SandboxStatus {
                mode: rt.mode,
                backend: rt.backend.clone(),
                session_allowed_paths: rt
                    .session_allowed_paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect(),
                degrade_reason: rt.degrade_reason.clone(),
            },
            Err(_) => SandboxStatus {
                mode: self.config.mode,
                backend: "unknown".to_owned(),
                session_allowed_paths: Vec::new(),
                degrade_reason: None,
            },
        }
    }

    pub async fn cleanup_session(&self, session_id: &SessionId) -> CoreResult<bool> {
        let removed = {
            let mut guard = self.active_handles.write().await;
            guard.remove(session_id)
        };
        let Some((provider, handle)) = removed else {
            return Ok(false);
        };
        clear_session_roots(&handle.id);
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
            clear_session_roots(&handle.id);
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
                clear_session_roots(&handle.id);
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

impl SandboxIsolationPlugin {
    /// Resolves the effective writable roots: the workspace (or the configured list)
    /// plus mid-session grants. `guard` mode keeps the OS layer denylist-only, so there
    /// is deliberately **no** toolchain-cache whitelist expansion here anymore — any
    /// known or future toolchain writes freely by default.
    fn effective_writable_paths(&self, workspace_root: &Path) -> Vec<PathBuf> {
        let session_extra: Vec<PathBuf> = self
            .runtime
            .read()
            .map(|rt| rt.session_allowed_paths.iter().cloned().collect())
            .unwrap_or_default();
        // `guard` substitutes the workspace for an empty list; `strict_untrusted` keeps
        // the profile list verbatim (an empty list + read_only_rootfs must stay empty so
        // the mutation-blocking check remains armed).
        let mut paths = if self.config.is_guard() && self.config.writable_paths.is_empty() {
            vec![workspace_root.to_path_buf()]
        } else {
            self.config.writable_paths.clone()
        };
        paths.extend(session_extra);
        paths
    }

    fn credential_paths(&self, workspace_root: &Path) -> Vec<PathBuf> {
        let home = home_dir();
        let mut creds = credential_deny_read_paths(&home, None);
        // Legacy / default harness homes carry stored credentials.
        creds.push(home.join(".qioqio").join("credentials.toml"));
        creds.push(workspace_root.join(".qioqio").join("credentials.toml"));
        // Profile-sensitive targets (`.env`, key material…) escalate at the app layer;
        // `denied_paths` is the OS deny-write list in guard mode and must not gate reads.
        creds.extend(self.config.sensitive_read_paths.iter().cloned());
        creds
    }

    fn protected_write_paths(&self, workspace_root: &Path) -> Vec<PathBuf> {
        if self.config.protected_write_paths.is_empty() && self.config.is_guard() {
            let mut paths = poisoning_protected_write_paths(&home_dir(), workspace_root);
            for sys in system_deny_write_roots() {
                if !paths.contains(&sys) {
                    paths.push(sys);
                }
            }
            paths
        } else {
            self.config.protected_write_paths.clone()
        }
    }

    fn record_backend(&self, backend: &str, degrade_reason: Option<String>) {
        if let Ok(mut rt) = self.runtime.write() {
            rt.backend = backend.to_owned();
            rt.degrade_reason = degrade_reason;
        }
    }

    fn deny_message(tool_name: &str, target_display: &str) -> CoreError {
        CoreError::HookBlocked {
            stage: qioqio_core::HookStage::WrapToolCall,
            plugin_id: PLUGIN_ID.to_owned(),
            reason: format_harness_policy_block(&format!(
                "sandbox guard denied '{tool_name}' targeting '{target_display}'; request operator scope approval if this is intended",
            )),
        }
    }

    /// Applies the `guard` tier checks with tiered HITL escalation. Returns the resolved
    /// denial error (if any) plus the scoped grants owned by the tool call.
    async fn guard_write_check(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: &ToolCallSpec,
    ) -> CoreResult<(Option<CoreError>, OnceGrants<'_>, Vec<PathBuf>, Vec<PathBuf>)> {
        let mut once_grants = OnceGrants {
            runtime: &self.runtime,
            handle_id: tool_ctx.sandbox_handle.as_ref().map(|handle| handle.id.clone()).unwrap_or_default(),
            roots: Vec::new(),
        };
        // 0. Cloud-metadata targets: red-alert approval before anything executes.
        if let Some(meta_target) = metadata_target_in_args(&call.arguments)
            && !self
                .escalate_metadata(ctx, &call.name, &meta_target)
                .await?
        {
            return Ok((
                Some(Self::deny_message(&call.name, &meta_target)),
                once_grants,
                Vec::new(),
                Vec::new(),
            ));
        }

        let workspace = &ctx.workspace_root;
        let credentials = self.credential_paths(workspace);
        let protected = self.protected_write_paths(workspace);
        let allowed = self.effective_writable_paths(workspace);
        let mut session_allowed: Vec<PathBuf> = self
            .runtime
            .read()
            .map(|rt| rt.session_allowed_paths.iter().cloned().collect())
            .unwrap_or_default();
        if !once_grants.handle_id.is_empty() {
            session_allowed.extend(lookup_session_roots(&once_grants.handle_id));
        }

        let is_write = WRITE_INTENT_TOOLS.contains(&call.name.as_str());
        let mut approved_writes = Vec::new();
        let mut approved_reads = Vec::new();

        for raw in extract_candidate_paths(&call.name, &call.arguments) {
            if raw.trim().is_empty() {
                continue;
            }
            let path = resolve_candidate(&raw, &tool_ctx.work_dir);
            let candidate = crate::m10_safety_guard::path_guard::canonicalize_with_nonexistent_tail(&path)
                .unwrap_or(path);

            // 1. Session grants (HITL choice 2 / `/sandbox allow`) pass everything first,
            //    including credential paths — zero hard blocks in interactive sessions.
            //    Explicit `@<path>` user references grant read-only access (never writes).
            //    Also propagate session-level grants to M10/tools via `approved_reads`/`approved_writes`.
            if session_allowed.iter().any(|p| path_is_under(&candidate, p)) {
                if is_write {
                    approved_writes.push(candidate.clone());
                } else {
                    approved_reads.push(candidate.clone());
                }
                continue;
            }
            if (!is_write
                && (qioqio_tools::explicit_read_grants::is_session_read_granted(
                    &ctx.session_id,
                    &candidate,
                ) || qioqio_tools::explicit_read_grants::is_sensitive_read_approved(
                    &ctx.session_id,
                    &candidate,
                )))
                || (is_write
                    && qioqio_tools::approved_write_scope::is_write_approved(
                        &ctx.session_id,
                        &candidate,
                    ))
            {
                continue;
            }

            // 2. Credential red lines: HighRisk escalation for reads AND writes in
            //    interactive sessions; deterministic deny when no approver is attached.
            //    `sensitive_read_paths` (profile `.env`/key globs) matches by raw
            //    argument name; `denied_paths` is the OS write-only list in guard mode
            //    and never gates reads.
            if credentials.iter().any(|c| path_is_under(&candidate, c))
                || is_denied_path(&raw, &self.config.sensitive_read_paths)
            {
                let already_pending = once_grants.roots
                    .iter()
                    .any(|g| path_is_under(&candidate, g));
                if already_pending {
                    if is_write {
                        approved_writes.push(candidate.clone());
                    } else {
                        approved_reads.push(candidate.clone());
                    }
                    continue;
                }
                let (verdict, session_granted) = self
                    .escalate_write(
                        ctx,
                        &call.name,
                        &candidate,
                        &once_grants.handle_id,
                        RiskTier::HighRisk,
                    )
                    .await?;
                if !verdict {
                    return Ok((
                        Some(Self::deny_message(&call.name, &candidate.display().to_string())),
                        once_grants,
                        Vec::new(),
                        Vec::new(),
                    ));
                }
                if is_write {
                    approved_writes.push(candidate.clone());
                } else {
                    approved_reads.push(candidate.clone());
                }
                if !session_granted {
                    let parent = candidate
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| candidate.clone());
                    once_grants.roots.push(parent);
                }
                continue;
            }
            if !is_write {
                continue;
            }

            // 3. Persistence-poisoning / system-dir write protection: HighRisk (red
            //    alert + 2-phase).
            let hit_protected = protected.iter().any(|p| path_is_under(&candidate, p))
                || is_denied_path(&raw, &protected);
            // 4. Out-of-workspace ordinary directory: Standard reminder (default focus
            //    `Allow once`), silencable via `cross_workspace_write_prompt`.
            let in_sandbox_worktree = tool_ctx.sandbox_handle.as_ref().is_some_and(|h| {
                h.kind == SandboxKind::GitWorktree && path_is_under(&candidate, &h.work_dir)
            });
            let in_allowed = allowed.iter().any(|p| path_is_under(&candidate, p))
                || path_is_under(&candidate, workspace)
                || in_sandbox_worktree;
            let cross_prompt_enabled = self
                .runtime
                .read()
                .map(|rt| rt.cross_workspace_write_prompt)
                .unwrap_or(self.config.cross_workspace_write_prompt);
            let needs_reminder = hit_protected || (!in_allowed && cross_prompt_enabled);
            if needs_reminder {
                let already_pending = once_grants.roots
                    .iter()
                    .any(|g| path_is_under(&candidate, g));
                if already_pending {
                    approved_writes.push(candidate.clone());
                    continue;
                }
                let tier = if hit_protected {
                    RiskTier::HighRisk
                } else {
                    RiskTier::Standard
                };
                let (verdict, session_granted) = self
                    .escalate_write(ctx, &call.name, &candidate, &once_grants.handle_id, tier)
                    .await?;
                if !verdict {
                    return Ok((
                        Some(Self::deny_message(&call.name, &candidate.display().to_string())),
                        once_grants,
                        Vec::new(),
                        Vec::new(),
                    ));
                }
                // Propagate BOTH Standard and HighRisk approved writes through to M10/tools
                // so a user-confirmed write is never re-blocked downstream.
                approved_writes.push(candidate.clone());
                if !session_granted {
                    let parent = candidate
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| candidate.clone());
                    once_grants.roots.push(parent);
                }
            } else if !in_allowed && !hit_protected {
                // Operator explicitly disabled cross-workspace write prompts: pass the
                // approved target through to m10 so ordinary out-of-workspace writes succeed.
                approved_writes.push(candidate.clone());
            }
        }
        Ok((None, once_grants, approved_writes, approved_reads))
    }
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
        if matches!(
            self.runtime.read().map(|rt| rt.mode),
            Ok(SandboxMode::Off)
        ) {
            self.record_backend("off", None);
            return Ok(HookDecision::Continue);
        }

        let resolved_provider = self.provider.as_ref().or(ctx.sandbox.as_ref()).cloned();

        let guard = matches!(
            self.runtime.read().map(|rt| rt.mode),
            Ok(SandboxMode::Guard)
        );

        let Some(provider) = resolved_provider else {
            if guard && self.config.fallback_policy == SandboxFallbackPolicy::Warn {
                self.record_backend(
                    "app-only",
                    Some("no sandbox provider bound; app-layer guards active".to_owned()),
                );
                return Ok(HookDecision::Continue);
            }
            if self.config.require_sandbox {
                return Ok(HookDecision::Block {
                    reason: "fail-closed: SandboxProvider required but none bound".to_owned(),
                });
            }
            return Ok(HookDecision::Continue);
        };

        let actual_kind = provider.kind();
        if self.config.strict_kind_match && actual_kind != self.config.kind
            && !guard
        {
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
                if guard && self.config.fallback_policy == SandboxFallbackPolicy::Warn {
                    self.record_backend(
                        "app-only",
                        Some("docker sandbox requires non-empty docker_image".to_owned()),
                    );
                    return Ok(HookDecision::Continue);
                }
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

        let writable_paths = self.effective_writable_paths(&ctx.workspace_root);
        let denied_paths = if guard {
            // Denylist-only guard posture: the OS layer gets the write-only blacklist
            // (credential stores, persistence points, system dirs). Reads stay fully
            // open so `git push/fetch`, `ssh`, `scp` and package managers work
            // untouched; credential reads stay guarded at the app layer by
            // `guard_write_check` HITL escalation instead.
            guard_deny_write_paths(&home_dir(), &ctx.workspace_root)
        } else {
            self.config.denied_paths.clone()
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
            denied_paths,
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
                if guard && self.config.fallback_policy == SandboxFallbackPolicy::Warn {
                    self.record_backend(
                        "app-only",
                        Some(format!("sandbox provision failed: {err}")),
                    );
                    return Ok(HookDecision::Continue);
                }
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
        self.record_backend("os", None);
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
        let current_mode = self
            .runtime
            .read()
            .map(|rt| rt.mode)
            .unwrap_or(self.config.mode);

        match current_mode {
            SandboxMode::Off => return next.call(call).await,
            SandboxMode::Guard => {
                let (denial, _once_grants, approved_writes, approved_reads) = self
                    .guard_write_check(ctx, tool_ctx, &call)
                    .await?;
                return match denial {
                    Some(err) => Err(err),
                    None => {
                        let run_with_writes = qioqio_tools::approved_write_scope::with_approved_write_scope(
                            &ctx.session_id,
                            approved_writes,
                            next.call(call),
                        );
                        if approved_reads.is_empty() {
                            run_with_writes.await
                        } else {
                            qioqio_tools::explicit_read_grants::with_approved_sensitive_read_scope(
                                &ctx.session_id,
                                approved_reads,
                                run_with_writes,
                            )
                            .await
                        }
                    }
                };
            }
            SandboxMode::StrictUntrusted => {}
        }

        if self.config.require_sandbox
            && matches!(current_mode, SandboxMode::StrictUntrusted)
            && tool_ctx.sandbox_handle.is_none()
        {
            let has_cached = self.active_handles.read().await.contains_key(&ctx.session_id);
            if !has_cached {
                return Err(CoreError::Sandbox(
                    "fail-closed: missing active sandbox handle".to_owned(),
                ));
            }
        }

        if matches!(current_mode, SandboxMode::StrictUntrusted) {
            for candidate in extract_candidate_paths(&call.name, &call.arguments) {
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
                    "write" | "edit" | "bash_pty"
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
            qioqio_sandbox::toolchain_caches::clear_session_roots(&handle.id);
            provider.teardown(&handle).await?;
        }

        if let Some(err) = merge_err {
            return Err(err);
        }
        Ok(())
    }
}
