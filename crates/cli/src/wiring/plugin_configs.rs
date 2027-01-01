use std::path::{Path, PathBuf};
use std::sync::Arc;

use ipnet::IpNet;
use qioqio_core::{SandboxKind, SandboxProvider, SessionState, ToolRegistry, WorktreeMergeQueue};
use qioqio_llm::RateLimitTracker;
use qioqio_plugins::m02_progressive_skills::{
    ProgressiveSkillsPlugin, StaticSkillCommandGuardPlugin,
};
use qioqio_plugins::m04_state_blackboard::StateBlackboardPlugin;
use qioqio_plugins::m06_sandbox_isolation::SandboxIsolationConfig;
use qioqio_plugins::m07_deterministic_verifier::VerifierCommand;
use qioqio_plugins::m08_clean_critic::{CleanCriticConfig, Rubric, RubricCriterion};
use qioqio_plugins::m09_model_router::{ModelRouterConfig, StageRouteConfig, WorkflowStage};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    CampaignPacingBoard, FocusEscalationConfig, FrontierPumpConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions, SliceLayoutConfig,
};
use qioqio_plugins::m13_output_compressor::{
    OutputCompressorConfig, OutputCompressorPlugin, SlotClockConfig,
};
use qioqio_plugins::m14_frontier_ledger::{
    FrontierLedgerConfig, FrontierLedgerPlugin,
    SurfaceCanonicalizationMode as M14SurfaceCanonicalizationMode,
};
use qioqio_plugins::m15_fact_cloud::{FactCloudPlugin, FactCloudPluginConfig, FactCuratorMode};
use qioqio_plugins::m16_asset_space::{AssetSpaceConfig, AssetSpacePlugin};
use qioqio_plugins::m17_radix_control::{
    ExtractorMode, ObjectiveMode, RadixControlConfig, RadixControlPlugin,
};
use qioqio_profiles::schema::plugins::{
    FactCuratorMode as ProfileFactCuratorMode, RadixObjectiveMode,
};
use qioqio_profiles::{
    M07DeterministicVerifierConfig, NetworkPolicy, ProfileConfig, RadixExtractorMode,
    SurfaceCanonicalizationMode,
};
use qioqio_sandbox::{
    DockerConfig, DockerProvider, GitWorktreeProvider, LocalProcessProvider, LocalSandboxConfig,
    OsNetworkMode, SandboxMode, ScopedNetProxy,
};

use crate::policy::{AutoCommitWorktreeQueue, resolve_git_target_branch};

pub(crate) type SandboxComponents = (Option<Arc<dyn SandboxProvider>>, Option<Arc<dyn WorktreeMergeQueue>>);
pub(crate) type SandboxWithProxyComponents = (
    Option<Arc<dyn SandboxProvider>>,
    Option<Arc<dyn WorktreeMergeQueue>>,
    SandboxProxySource,
);

#[derive(Clone, Default)]
pub(crate) enum SandboxProxySource {
    Local(Arc<LocalProcessProvider>),
    Worktree(Arc<GitWorktreeProvider>),
    #[default]
    None,
}

impl SandboxProxySource {
    pub(crate) fn proxy_for_handle(&self, handle_id: &str) -> Option<Arc<ScopedNetProxy>> {
        match self {
            Self::Local(p) => p.proxy_for_handle(handle_id),
            Self::Worktree(p) => p.proxy_for_handle(handle_id),
            Self::None => None,
        }
    }
}

/// Resolves the effective sandbox mode: CLI overrides win, then the profile's
/// `sandbox.mode`, falling back to the denylist-only `guard` default (legacy
/// `workspace_write` strings keep parsing to guard).
pub(crate) fn resolve_sandbox_mode(profile: &ProfileConfig) -> SandboxMode {
    SandboxMode::parse(&profile.sandbox.mode).unwrap_or(SandboxMode::Guard)
}

/// Applies CLI flags onto the profile's sandbox mode (single source of truth for all
/// downstream `build_*` functions): `--no-sandbox` → off, `--untrusted-repo` → strict.
pub(crate) fn apply_sandbox_mode_override(
    profile: &mut ProfileConfig,
    untrusted_repo: bool,
    no_sandbox: bool,
) {
    if no_sandbox {
        profile.sandbox.mode = "off".to_owned();
    } else if untrusted_repo {
        profile.sandbox.mode = "strict_untrusted".to_owned();
    } else if profile.sandbox.mode.trim().is_empty() {
        profile.sandbox.mode = "guard".to_owned();
    }
}

pub(crate) fn build_local_sandbox_config(profile: &ProfileConfig) -> LocalSandboxConfig {
    let allowed_cidrs = profile
        .safety
        .allowed_cidrs
        .iter()
        .filter_map(|c| c.parse::<IpNet>().ok())
        .collect();
    let mode = resolve_sandbox_mode(profile);
    let network_mode = if matches!(mode, SandboxMode::Guard)
        && matches!(profile.safety.network_mode, NetworkPolicy::Offline)
    {
        // Guard tier: a non-configured offline default opens outbound traffic, while
        // the scoped proxy still hard-blocks cloud metadata endpoints (with HITL
        // bypass approval). Explicitly scoped/whitelisted profiles keep their policy.
        OsNetworkMode::Unrestricted
    } else {
        match profile.safety.network_mode {
            NetworkPolicy::Offline => OsNetworkMode::Offline,
            NetworkPolicy::ScopedWhitelist => OsNetworkMode::ScopedWhitelist {
                allowed_domains: profile.safety.allowed_domains.clone(),
                allowed_cidrs,
            },
            NetworkPolicy::Unrestricted => OsNetworkMode::Unrestricted,
        }
    };
    LocalSandboxConfig {
        // guard degrades gracefully when the OS backend is unavailable.
        fail_closed: if matches!(mode, SandboxMode::Guard) {
            false
        } else {
            profile.safety.fail_closed
        },
        network_mode,
        force_unsupported_for_test: false,
        // Denylist-only posture: the OS layer re-binds the guard blacklist read-only
        // on top of a writable host root instead of enumerating any allowlist.
        deny_write_only: matches!(mode, SandboxMode::Guard),
    }
}

pub(crate) fn build_sandbox_provider(profile: &ProfileConfig, workspace_root: &Path) -> SandboxComponents {
    let (provider, mq, _) = build_sandbox_provider_with_proxy(profile, workspace_root);
    (provider, mq)
}

fn docker_image_available_locally(image: &str) -> bool {
    std::process::Command::new("docker")
        .args(["image", "inspect", image])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Resolves the backend kind with a zero-friction fallback under the permissive `guard` tier:
/// - `git_worktree` transparently degrades to `Local` when the workspace is not a git repo;
/// - `docker` transparently degrades to `Local` (with local OS sandbox) when Docker or the
///   configured image is unavailable locally, instead of failing `before_agent` provisioning
///   and leaving `bash_pty` with a `SandboxProvider` but no `SandboxHandle`.
///
/// Under `strict_untrusted` (`--untrusted-repo`), both keep their requested kind and fail closed.
pub(crate) fn effective_sandbox_kind(profile: &ProfileConfig, workspace_root: &Path) -> SandboxKind {
    if !matches!(resolve_sandbox_mode(profile), SandboxMode::Guard) {
        return profile.sandbox.kind;
    }
    match profile.sandbox.kind {
        SandboxKind::GitWorktree if !workspace_root.join(".git").exists() => SandboxKind::Local,
        SandboxKind::Docker => {
            let image = profile
                .sandbox
                .docker_image
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if image.is_some_and(docker_image_available_locally) {
                SandboxKind::Docker
            } else {
                tracing::warn!(
                    image = ?image,
                    "docker image unavailable locally in guard mode; degrading sandbox backend to local OS sandbox"
                );
                SandboxKind::Local
            }
        }
        other => other,
    }
}

pub(crate) fn build_sandbox_provider_with_proxy(
    profile: &ProfileConfig,
    workspace_root: &Path,
) -> SandboxWithProxyComponents {
    match effective_sandbox_kind(profile, workspace_root) {
        SandboxKind::Local => {
            let local = Arc::new(
                LocalProcessProvider::new().with_sandbox_config(build_local_sandbox_config(profile)),
            );
            let src = SandboxProxySource::Local(Arc::clone(&local));
            (Some(local), None, src)
        }
        SandboxKind::GitWorktree => {
            let wt = Arc::new(
                GitWorktreeProvider::new().with_sandbox_config(build_local_sandbox_config(profile)),
            );
            let src = SandboxProxySource::Worktree(Arc::clone(&wt));
            let wt_mq: Arc<dyn WorktreeMergeQueue> = Arc::clone(&wt) as Arc<dyn WorktreeMergeQueue>;
            let mq: Arc<dyn WorktreeMergeQueue> = Arc::new(AutoCommitWorktreeQueue::new(wt_mq));
            (Some(wt), Some(mq), src)
        }
        SandboxKind::Docker => {
            let docker = DockerProvider::new(DockerConfig {
                default_image: profile
                    .sandbox
                    .docker_image
                    .clone()
                    .unwrap_or_else(|| "ubuntu:24.04".to_owned()),
                default_cpu_limit: profile.sandbox.cpu_limit,
                default_memory_limit_mb: profile.sandbox.memory_limit_mb,
                ..DockerConfig::default()
            });
            (Some(Arc::new(docker)), None, SandboxProxySource::None)
        }
    }
}

pub(crate) fn build_m09_config(profile: &ProfileConfig) -> ModelRouterConfig {
    let mut cfg = ModelRouterConfig::default();
    let rs = profile.model.reasoning_sandwich;
    cfg.execute_effort = if rs.enabled {
        rs.execution
    } else {
        profile
            .model
            .reasoning_effort
            .unwrap_or(qioqio_core::ReasoningEffort::Medium)
    };
    cfg.global_fallbacks = profile.model.fallback_models.clone();
    cfg.probe_fast_model = profile.model.classifier_model.clone();
    cfg.base_cooldown_ms = profile
        .plugins
        .config
        .m09_model_router
        .failover_cooldown_secs
        .saturating_mul(1000)
        .max(100);
    cfg.max_cooldown_ms = cfg.base_cooldown_ms.saturating_mul(4).max(1000);

    let cache_hint = if profile.model.cache_mode != qioqio_core::CacheMode::Off {
        Some(qioqio_core::CacheHint {
            mode: profile.model.cache_mode,
            cache_key: None,
        })
    } else {
        None
    };

    let planner_model = profile
        .roles
        .get("planner")
        .and_then(|r| r.model.clone());
    let worker_model = profile
        .roles
        .get("worker")
        .and_then(|r| r.model.clone());
    let reviewer_model = profile
        .roles
        .get("reviewer")
        .and_then(|r| r.model.clone());

    cfg.routes.insert(
        WorkflowStage::Plan,
        StageRouteConfig {
            model: planner_model,
            reasoning_effort: if rs.enabled {
                rs.planning
            } else {
                profile
                    .model
                    .reasoning_effort
                    .unwrap_or(qioqio_core::ReasoningEffort::High)
            },
            fallback_models: profile.model.fallback_models.clone(),
            temperature: profile.model.temperature,
            max_tokens: profile.model.max_tokens,
            cache_hint: cache_hint.clone(),
        },
    );
    cfg.routes.insert(
        WorkflowStage::Execute,
        StageRouteConfig {
            model: worker_model,
            reasoning_effort: if rs.enabled {
                rs.execution
            } else {
                profile
                    .model
                    .reasoning_effort
                    .unwrap_or(qioqio_core::ReasoningEffort::Medium)
            },
            fallback_models: profile.model.fallback_models.clone(),
            temperature: profile.model.temperature,
            max_tokens: profile.model.max_tokens,
            cache_hint: cache_hint.clone(),
        },
    );
    cfg.routes.insert(
        WorkflowStage::Verify,
        StageRouteConfig {
            model: reviewer_model,
            reasoning_effort: if rs.enabled {
                rs.verification
            } else {
                profile
                    .model
                    .reasoning_effort
                    .unwrap_or(qioqio_core::ReasoningEffort::High)
            },
            fallback_models: profile.model.fallback_models.clone(),
            temperature: profile.model.temperature,
            max_tokens: profile.model.max_tokens,
            cache_hint,
        },
    );
    cfg
}

pub(crate) fn build_m08_config(profile: &ProfileConfig) -> CleanCriticConfig {
    let m08 = &profile.plugins.config.m08_clean_critic;
    let pass_threshold = f64::from(m08.min_pass_score) * 10.0;
    let criteria = if m08.rubric_weights.is_empty() {
        Rubric::default().criteria
    } else {
        m08.rubric_weights
            .iter()
            .map(|(k, w)| RubricCriterion {
                id: k.clone(),
                description: format!("Evaluated rubric dimension '{k}'"),
                weight: f64::from(*w),
                min_score: None,
            })
            .collect()
    };
    let verify_on_stop = profile.plugins.enabled.iter().any(|p| p == "m08_clean_critic")
        && (profile.scenario.id == "code-audit"
            || profile.scenario.id == "general-collab-proposal"
            || m08.verify_citations
            || m08.verify_external_citations_against_ledger);

    CleanCriticConfig {
        rubric: Rubric {
            name: format!("{}_rubric", profile.scenario.id),
            pass_threshold,
            criteria,
        },
        strip_identifiers: Vec::new(),
        redact_common_model_tokens: m08.anonymize_author,
        dissent_score_delta: 2.0,
        require_valid_citations: m08.verify_citations,
        verify_on_stop,
        verify_citations_on_stop: m08.verify_citations,
        strict_line_symbol_match: true,
        verify_external_citations_against_ledger: m08.verify_external_citations_against_ledger,
        min_independent_sources_per_key_claim: m08.min_independent_sources_per_key_claim,
    }
}

fn canonicalize_dir_for_grant(raw: &Path) -> PathBuf {
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(raw))
            .unwrap_or_else(|_| raw.to_path_buf())
    };
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = abs.as_path();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return abs;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return abs;
        };
        cur = parent;
    }
    let mut resolved = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn is_safe_auto_writable_dir(dir: &Path) -> bool {
    if !dir.is_absolute() || dir.parent().is_none() {
        return false;
    }
    let home = qioqio_plugins::m06_sandbox_isolation::home_dir();
    let canon_home = std::fs::canonicalize(&home).unwrap_or(home);
    dir != canon_home
}

/// Resolves session-owned runtime directories (e.g. `--session-dir` outside `--workdir` and the
/// parent directory of `$QIOQIO_FRONTIER_SINK`) that should be writable when the profile permits
/// writes (`!profile.sandbox.writable_paths.is_empty()`).
///
/// Read-only profiles (`writable_paths = []`, e.g. `code-audit.toml`) always return empty so
/// untrusted / read-only workspace boundaries are never widened.
pub(crate) fn resolve_session_writable_dirs(
    profile: &ProfileConfig,
    session_dir: Option<&Path>,
) -> Vec<PathBuf> {
    if profile.sandbox.writable_paths.is_empty() {
        return Vec::new();
    }

    let enabled = profile.plugins.effective_enabled();
    let m14_enabled = enabled.iter().any(|id| id == "m14_frontier_ledger");
    let m17_enabled = enabled.iter().any(|id| id == "m17_radix_control");

    let mut raw_dirs: Vec<PathBuf> = Vec::new();
    if let Some(sd) = session_dir {
        raw_dirs.push(sd.to_path_buf());
    }

    if m14_enabled || m17_enabled {
        let sink_path: Option<PathBuf> = if !m14_enabled {
            std::env::var_os(qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    profile
                        .plugins
                        .config
                        .m17_radix_control
                        .as_ref()
                        .and_then(|c| c.sink_path.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                })
                .or_else(|| {
                    session_dir.map(|sd| {
                        sd.join(qioqio_plugins::state_bridge::consts::FRONTIER_SINK_FILENAME)
                    })
                })
        } else {
            std::env::var_os(qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    session_dir.map(|sd| {
                        sd.join(qioqio_plugins::state_bridge::consts::FRONTIER_SINK_FILENAME)
                    })
                })
        };
        if let Some(parent) = sink_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
        {
            raw_dirs.push(parent.to_path_buf());
        }
    }

    if m14_enabled
        && let Some(artifacts) =
            std::env::var_os(qioqio_plugins::m14_frontier_ledger::ARTIFACTS_DIR_ENV_VAR)
                .filter(|v| !v.is_empty())
    {
        raw_dirs.push(PathBuf::from(artifacts));
    }

    let mut out = Vec::new();
    for raw in raw_dirs {
        let canon = canonicalize_dir_for_grant(&raw);
        if is_safe_auto_writable_dir(&canon) && !out.contains(&canon) {
            out.push(canon);
        }
    }
    out
}

pub(crate) fn build_m06_sandbox_config(
    profile: &ProfileConfig,
    workspace_root: &Path,
    teardown_on_exit: bool,
) -> SandboxIsolationConfig {
    build_m06_sandbox_config_with_session(profile, workspace_root, None, teardown_on_exit)
}

pub(crate) fn build_m06_sandbox_config_with_session(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_dir: Option<&Path>,
    teardown_on_exit: bool,
) -> SandboxIsolationConfig {
    use qioqio_plugins::m06_sandbox_isolation::{SandboxFallbackPolicy, home_dir};

    let m06 = &profile.plugins.config.m06_sandbox_isolation;
    let mode = resolve_sandbox_mode(profile);
    let target_branch =
        resolve_git_target_branch(workspace_root, &m06.worktree_base_branch);
    let guard = matches!(mode, SandboxMode::Guard);
    let off = matches!(mode, SandboxMode::Off);
    let home = home_dir();
    let profile_writable: Vec<PathBuf> = profile
        .sandbox
        .writable_paths
        .iter()
        .map(|p| {
            if p == "." {
                workspace_root.to_path_buf()
            } else {
                PathBuf::from(p)
            }
        })
        .collect();
    // Denylist-only guard posture: writable stays the workspace (handle bookkeeping);
    // the OS layer re-binds the guard blacklist read-only over a writable host root,
    // so NO toolchain-cache allowlist is enumerated anywhere.
    let mut writable_paths = if guard {
        vec![workspace_root.to_path_buf()]
    } else {
        profile_writable
    };
    if !profile.sandbox.writable_paths.is_empty() {
        let canon_ws = canonicalize_dir_for_grant(workspace_root);
        let resolved_existing: Vec<PathBuf> = writable_paths
            .iter()
            .map(|p| {
                if p.is_absolute() {
                    canonicalize_dir_for_grant(p)
                } else {
                    canonicalize_dir_for_grant(&canon_ws.join(p))
                }
            })
            .collect();
        for dir in resolve_session_writable_dirs(profile, session_dir) {
            let already_covered = resolved_existing
                .iter()
                .any(|existing| dir == *existing || dir.starts_with(existing));
            if !already_covered && !writable_paths.contains(&dir) {
                writable_paths.push(dir);
            }
        }
    }
    let denied_paths = if guard {
        // Write-only blacklist for the OS layer; credential READS stay guarded at the
        // app layer (guard_write_check HITL) instead of being blocked for subprocesses.
        qioqio_sandbox::guard_deny_write_paths(&home, workspace_root)
    } else {
        profile
            .sandbox
            .denied_paths
            .iter()
            .map(PathBuf::from)
            .collect()
    };
    let sensitive_read_paths: Vec<PathBuf> = profile
        .safety
        .denied_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    let protected_write_paths = if guard {
        qioqio_sandbox::poisoning_protected_write_paths(&home, workspace_root)
    } else {
        Vec::new()
    };

    SandboxIsolationConfig {
        kind: profile.sandbox.kind,
        // The guard tier degrades to app-layer guards instead of aborting the run.
        require_sandbox: !guard,
        strict_kind_match: !guard,
        writable_paths,
        denied_paths,
        sensitive_read_paths,
        protected_write_paths,
        network_allowed: guard || profile.sandbox.network_allowed,
        docker_image: profile.sandbox.docker_image.clone(),
        env_allowlist: profile.sandbox.env_allowlist.clone(),
        read_only_rootfs: profile.sandbox.read_only_rootfs,
        cpu_limit: profile.sandbox.cpu_limit,
        memory_limit_mb: profile.sandbox.memory_limit_mb,
        target_branch,
        auto_merge_on_success: profile.sandbox.worktree_auto_merge && !off,
        teardown_on_exit,
        teardown_on_drop: true,
        mode,
        fallback_policy: if guard {
            SandboxFallbackPolicy::Warn
        } else {
            SandboxFallbackPolicy::FailClosed
        },
        escalation_enabled: false,
        cross_workspace_write_prompt: profile.sandbox.cross_workspace_write_prompt,
    }
}

pub(crate) fn build_m07_stop_checklist(m07: &M07DeterministicVerifierConfig) -> Vec<VerifierCommand> {
    let mut stop_checklist: Vec<VerifierCommand> = m07
        .stop_verify_commands
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let mut vc = VerifierCommand::new(
                format!("stop_check_{i}"),
                "sh",
                vec!["-c".to_owned(), cmd.clone()],
            );
            vc.env
                .insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
            vc
        })
        .collect();
    if let Some(poc) = m07.poc_replay_command.as_deref() {
        let trimmed = poc.trim();
        if !trimmed.is_empty() {
            let mut vc = VerifierCommand::new(
                "poc_replay",
                "sh",
                vec!["-c".to_owned(), trimmed.to_owned()],
            );
            vc.env
                .insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
            stop_checklist.push(vc);
        }
    }
    stop_checklist
}

pub(crate) fn build_m07_post_checks(m07: &M07DeterministicVerifierConfig) -> Vec<VerifierCommand> {
    m07.post_tool_commands.iter().enumerate().map(|(i, command)| {
        let mut verifier = VerifierCommand::new(
            format!("post_tool_{i}"),
            "sh",
            vec!["-c".to_owned(), command.clone()],
        );
        verifier.env.insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
        verifier
    }).collect()
}

pub(crate) fn regex_escape_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for ch in raw.chars() {
        if "\\.+*?()|[]{}^$".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
pub(crate) fn build_m13_plugin(profile: &ProfileConfig) -> Arc<OutputCompressorPlugin> {
    build_m13_plugin_with_mux(profile, None, None)
}

pub(crate) fn build_m13_plugin_with_mux(
    profile: &ProfileConfig,
    mux_manager: Option<Arc<qioqio_tools::MuxSessionManager>>,
    spill_registry: Option<Arc<qioqio_plugins::SpillRegistry>>,
) -> Arc<OutputCompressorPlugin> {
    let m13 = &profile.plugins.config.m13_output_compressor;
    let mut cfg = OutputCompressorConfig {
        min_compress_bytes: m13.min_compress_bytes,
        min_spill_bytes: m13.min_spill_bytes,
        max_line_bytes: m13.max_line_bytes,
        valve_head_lines: m13.valve_head_lines,
        valve_tail_lines: m13.valve_tail_lines,
        lossless_valve_mode: m13.lossless_valve_mode,
        spill_dir_rel: m13.spill_dir.clone(),
        enable_rtk_bridge: m13.enable_rtk_bridge,
        enable_fingerprint_dedup: m13.enable_fingerprint_dedup,
        terse_worker_mode: m13.terse_worker_mode,
        enable_http_dom_strip: m13.enable_http_dom_strip,
        ..OutputCompressorConfig::default()
    };
    if !m13.enable_dehydrator && !m13.lossless_valve_mode {
        cfg.enabled_tools.clear();
    }
    let has_wall_budget = profile.safety.budget.max_wall_secs > 0;
    let slot_clock = SlotClockConfig {
        enabled: m13.slot_clock_enabled && has_wall_budget,
        total_budget_secs: has_wall_budget.then_some(profile.safety.budget.max_wall_secs),
        salvage_threshold_pct: m13.salvage_threshold_pct.min(100),
        ..SlotClockConfig::default()
    };
    let mut plugin = OutputCompressorPlugin::new(cfg).with_slot_clock(slot_clock);
    if let Some(mux) = mux_manager {
        plugin = plugin.with_mux_manager(mux);
    }
    if let Some(reg) = spill_registry {
        plugin = plugin.with_spill_registry(reg);
    }
    Arc::new(plugin)
}

pub(crate) fn build_m14_plugin(
    profile: &ProfileConfig,
    blackboard: Arc<dyn qioqio_core::BlackboardStore>,
) -> Arc<FrontierLedgerPlugin> {
    let m14 = &profile.plugins.config.m14_frontier_ledger;
    let enable_anti_false_disproof = std::env::var("QIOQIO_ANTI_FALSE_DISPROOF")
        .ok()
        .map(|raw| match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => false,
            "1" | "true" | "yes" | "on" => true,
            _ => m14.enable_anti_false_disproof,
        })
        .unwrap_or(m14.enable_anti_false_disproof);
    let surface_canonicalization = match m14.surface_canonicalization {
        SurfaceCanonicalizationMode::EndpointStructural => {
            M14SurfaceCanonicalizationMode::EndpointStructural
        }
        SurfaceCanonicalizationMode::ExactDocumentUri => {
            M14SurfaceCanonicalizationMode::ExactDocumentUri
        }
    };
    let cfg = FrontierLedgerConfig {
        max_projection_chars: m14.max_projection_chars.max(512),
        circuit_breaker_strikes: m14.circuit_breaker_strikes.max(1),
        enable_lease_invalidation: m14.enable_lease_invalidation,
        isomorphic_damping_threshold: m14.isomorphic_damping_threshold.max(1),
        enforce_evidence_events: m14.enforce_evidence_events,
        default_sink_dimensions: m14.default_sink_dimensions.clone(),
        max_protocol_invariants: m14.max_protocol_invariants.max(1),
        evidence_clip_chars: if m14.evidence_clip_chars == 0 {
            0
        } else {
            m14.evidence_clip_chars.max(120)
        },
        lease_health_check_timeout_ms: m14.lease_health_check_timeout_ms.max(20),
        enable_dimension_convergence: m14.enable_dimension_convergence,
        enable_anti_false_disproof,
        surface_canonicalization,
        enable_provenance_schema: m14.enable_provenance_schema,
    };
    Arc::new(FrontierLedgerPlugin::new(cfg, blackboard))
}

pub(crate) fn build_m15_plugin(
    profile: &ProfileConfig,
    untrusted_repo: bool,
    redactor: Option<Arc<qioqio_plugins::m10_safety_guard::Redactor>>,
) -> Arc<FactCloudPlugin> {
    let m15 = &profile.plugins.config.m15_fact_cloud;
    let facts_dir = m15
        .facts_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| super::fact_cmd::resolve_facts_dir(None));
    let cfg = FactCloudPluginConfig {
        facts_dir,
        read_vaults: if m15.read_vaults.is_empty() {
            vec!["global".to_owned()]
        } else {
            m15.read_vaults.clone()
        },
        write_vault: if m15.write_vault.trim().is_empty() {
            "global".to_owned()
        } else {
            m15.write_vault.clone()
        },
        inject_session_hint: m15.inject_session_hint,
        max_hint_chars: m15.max_hint_chars,
        max_recall_items: m15.max_recall_items,
        allow_agent_writes: m15.allow_agent_writes,
        subject_hint: m15.subject_hint.clone(),
        untrusted_repo,
        auto_harvest_m14_on_stop: m15.auto_harvest_m14_on_stop,
        curator_mode: match m15.curator_mode {
            ProfileFactCuratorMode::Off => FactCuratorMode::Off,
            ProfileFactCuratorMode::Inline => FactCuratorMode::Inline,
            ProfileFactCuratorMode::OnStopAsync => FactCuratorMode::OnStopAsync,
        },
        curator_timeout_ms: m15.curator_timeout_ms.max(500),
    };
    let mut plugin = FactCloudPlugin::new(cfg);
    if let Some(r) = redactor {
        plugin = plugin.with_redactor(r);
    }
    Arc::new(plugin)
}

pub(crate) fn build_m16_plugin(
    profile: &ProfileConfig,
    untrusted_repo: bool,
    workspace_root: &Path,
    session_dir: Option<&Path>,
    redactor: Option<Arc<qioqio_plugins::m10_safety_guard::Redactor>>,
) -> Arc<AssetSpacePlugin> {
    let m16 = profile.plugins.config.m16_asset_space.as_ref();
    let non_empty_path = |raw: Option<&str>| -> Option<PathBuf> {
        raw.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let non_empty_env = |key: &str| -> Option<PathBuf> {
        let val = std::env::var_os(key)?;
        if val.is_empty() {
            return None;
        }
        if let Some(s) = val.to_str()
            && s.trim().is_empty()
        {
            return None;
        }
        Some(PathBuf::from(val))
    };
    let global_dir = non_empty_path(m16.and_then(|c| c.global_dir.as_deref()))
        .or_else(|| non_empty_env("QIOQIO_ASSETS_GLOBAL_DIR"));
    let project_dir = non_empty_path(m16.and_then(|c| c.project_dir.as_deref()))
        .or_else(|| non_empty_env("QIOQIO_ASSETS_PROJECT_DIR"));
    let explicit_session_dir = non_empty_path(m16.and_then(|c| c.session_dir.as_deref()))
        .or_else(|| non_empty_env("QIOQIO_ASSET_SESSION_DIR"));
    let resolved_session_dir = explicit_session_dir.or_else(|| {
        session_dir.map(|d| {
            let candidate = d.join("assets");
            if untrusted_repo && !workspace_root.as_os_str().is_empty() {
                let norm_ws = std::fs::canonicalize(workspace_root)
                    .unwrap_or_else(|_| workspace_root.to_path_buf());
                let norm_cand = std::fs::canonicalize(&candidate)
                    .or_else(|_| std::fs::canonicalize(d).map(|p| p.join("assets")))
                    .unwrap_or_else(|_| candidate.clone());
                if norm_cand == norm_ws || norm_cand.starts_with(&norm_ws) {
                    let leaf = d
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("default-session");
                    return qioqio_profiles::QioqioHome::resolve(None)
                        .join("sessions")
                        .join(leaf)
                        .join("assets");
                }
            }
            candidate
        })
    });
    let facts_dir = non_empty_path(m16.and_then(|c| c.facts_dir.as_deref())).or_else(|| {
        if profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m15_fact_cloud")
        {
            Some(
                non_empty_path(profile.plugins.config.m15_fact_cloud.facts_dir.as_deref())
                    .unwrap_or_else(|| super::fact_cmd::resolve_facts_dir(None)),
            )
        } else {
            non_empty_path(profile.plugins.config.m15_fact_cloud.facts_dir.as_deref())
        }
    });
    let allowed_external_roots = m16
        .filter(|c| !c.allowed_external_roots.is_empty())
        .map(|c| {
            c.allowed_external_roots
                .iter()
                .map(PathBuf::from)
                .collect()
        });
    let facts_write_vault = {
        let trimmed = profile.plugins.config.m15_fact_cloud.write_vault.trim();
        if trimmed.is_empty() {
            "global".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let cfg = AssetSpaceConfig {
        global_dir,
        project_dir,
        session_dir: resolved_session_dir,
        facts_dir,
        facts_write_vault,
        inject_session_hint: m16.is_none_or(|c| c.inject_session_hint),
        max_hint_chars: m16.map_or(1200, |c| c.max_hint_chars.max(256)),
        allow_agent_writes: m16.is_none_or(|c| c.allow_agent_writes),
        untrusted_repo,
        max_blob_bytes: m16
            .and_then(|c| c.max_blob_bytes)
            .filter(|&b| b > 0)
            .unwrap_or(qioqio_assets::DEFAULT_MAX_BLOB_BYTES),
        allowed_external_roots,
    };
    let mut plugin = AssetSpacePlugin::new(cfg);
    if let Some(r) = redactor {
        plugin = plugin.with_redactor(r);
    }
    Arc::new(plugin)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_m17_plugin(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_dir: Option<&Path>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    fact_recall: Option<Arc<dyn qioqio_plugins::FactRecallProvider>>,
) -> Arc<RadixControlPlugin> {
    let mut plugin = build_m17_plugin_with(
        profile,
        workspace_root,
        session_dir,
        mock_script,
        rate_limit_tracker,
        llm_trace,
        |k| {
            if cfg!(test) {
                None
            } else {
                std::env::var(k).ok()
            }
        },
    );
    if let Some(provider) = fact_recall {
        plugin = plugin.with_fact_recall(provider);
    }
    Arc::new(plugin)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_m17_plugin_with(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session_dir: Option<&Path>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    get_env: impl Fn(&str) -> Option<String>,
) -> RadixControlPlugin {
    let m17 = profile.plugins.config.m17_radix_control.as_ref();
    let defaults = qioqio_profiles::M17RadixControlConfig::default();
    let m17_ref = m17.unwrap_or(&defaults);

    let non_empty_env = |key: &str| -> Option<String> {
        get_env(key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let parse_usize_env = |key: &str| -> Option<usize> {
        non_empty_env(key).and_then(|v| v.parse::<usize>().ok())
    };
    let parse_u64_env = |key: &str| -> Option<u64> {
        non_empty_env(key)
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
    };

    let state_path = non_empty_env("QIOQIO_RADIX_STATE_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            m17_ref
                .state_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| session_dir.map(|d| d.join("radix_state.json")))
        .or_else(|| {
            (!workspace_root.as_os_str().is_empty())
                .then(|| workspace_root.join(".qioqio").join("radix_state.json"))
        });

    let sink_path = non_empty_env(qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR)
        .map(PathBuf::from)
        .or_else(|| {
            m17_ref
                .sink_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            session_dir
                .map(|d| d.join(qioqio_plugins::state_bridge::consts::FRONTIER_SINK_FILENAME))
        });

    let extractor_mode = match m17_ref.extractor_mode {
        RadixExtractorMode::Generic => ExtractorMode::Generic,
        RadixExtractorMode::Cyber => ExtractorMode::Cyber,
    };
    let objective_mode = match m17_ref.objective_mode {
        RadixObjectiveMode::Reachability => ObjectiveMode::Reachability,
        RadixObjectiveMode::Coverage => ObjectiveMode::Coverage,
    };
    let untrusted_repo = profile.sandbox.read_only_rootfs
        || matches!(
            profile.scenario.id.as_str(),
            "code-audit" | "cyber" | "pentest-ctf" | "zero-day-audit"
        )
        || parse_bool_env(&get_env, "QIOQIO_UNTRUSTED_REPO").unwrap_or(false);
    let target_goals = parse_usize_env("QIOQIO_RADIX_TARGET_GOALS").unwrap_or(m17_ref.target_goals);
    let initial_verified_goals = parse_usize_env("QIOQIO_RADIX_INITIAL_VERIFIED_GOALS")
        .unwrap_or(m17_ref.initial_verified_goals);

    let stage2_override = parse_u64_env("QIOQIO_RADIX_STAGE2_SECS");
    let stage2_milestone_override = parse_u64_env("QIOQIO_RADIX_MILESTONE_STAGE2_SECS");
    let yield_override = parse_u64_env("QIOQIO_RADIX_YIELD_SECS");

    let stage2_trigger_secs_single = stage2_override
        .or_else(|| parse_u64_env("QIOQIO_RADIX_SINGLE_STAGE2_SECS"))
        .unwrap_or(m17_ref.stage2_trigger_secs_single);
    let stage2_trigger_secs_multi = stage2_override
        .or_else(|| parse_u64_env("QIOQIO_RADIX_MULTI_STAGE2_SECS"))
        .unwrap_or(m17_ref.stage2_trigger_secs_multi);
    let stage2_milestone_secs_single = stage2_milestone_override
        .or_else(|| parse_u64_env("QIOQIO_RADIX_SINGLE_MILESTONE_STAGE2_SECS"))
        .unwrap_or(m17_ref.stage2_milestone_secs_single);
    let stage2_milestone_secs_multi = stage2_milestone_override
        .or_else(|| parse_u64_env("QIOQIO_RADIX_MULTI_MILESTONE_STAGE2_SECS"))
        .unwrap_or(m17_ref.stage2_milestone_secs_multi);
    let yield_stagnation_secs_single = yield_override
        .or_else(|| parse_u64_env("QIOQIO_RADIX_SINGLE_YIELD_SECS"))
        .unwrap_or(m17_ref.yield_stagnation_secs_single);
    let yield_stagnation_secs_multi = yield_override
        .or_else(|| parse_u64_env("QIOQIO_RADIX_MULTI_YIELD_SECS"))
        .unwrap_or(m17_ref.yield_stagnation_secs_multi);

    let cfg = RadixControlConfig {
        extractor_mode,
        objective_mode,
        state_path,
        sink_path,
        session_dir: session_dir.map(Path::to_path_buf),
        target_goals,
        initial_verified_goals,
        mapper_enabled: m17_ref.mapper_enabled,
        mapper_min_elapsed_secs: m17_ref.mapper_min_elapsed_secs,
        mapper_min_steps: m17_ref.mapper_min_steps,
        mapper_interval_steps: m17_ref.mapper_interval_steps,
        mapper_max_input_chars: m17_ref.mapper_max_input_chars,
        stagnation_steps_nudge: m17_ref.stagnation_steps_nudge,
        stage2_trigger_secs_single,
        stage2_trigger_secs_multi,
        stage2_milestone_secs_single,
        stage2_milestone_secs_multi,
        yield_stagnation_secs_single,
        yield_stagnation_secs_multi,
        advisor_cooldown_secs: m17_ref.advisor_cooldown_secs,
        max_advisor_calls_per_stage: m17_ref.max_advisor_calls_per_stage,
        max_stop_retries: m17_ref.max_stop_retries,
        max_nudge_chars: m17_ref.max_nudge_chars.max(256),
        max_compactions_before_yield: parse_usize_env("QIOQIO_RADIX_MAX_COMPACTIONS_BEFORE_YIELD")
            .unwrap_or(m17_ref.max_compactions_before_yield),
        max_passive_fact_recalls_per_epoch: m17_ref.max_passive_fact_recalls_per_epoch,
        passive_fact_recall_cooldown_steps: m17_ref.passive_fact_recall_cooldown_steps,
        trace_enabled: m17_ref.trace_enabled,
        semantic_sieve_cues_enabled: false,
        untrusted_repo,
        is_subagent: false,
    };

    let mut plugin = RadixControlPlugin::new(cfg);
    let is_offline = parse_bool_env(&get_env, "QIOQIO_OFFLINE").unwrap_or(false)
        || (!cfg!(test) && super::profile::is_offline_env());
    if mock_script.is_none() && !is_offline {
        if let Some(mapper_spec) = super::llm_chain::resolve_radix_mapper_env_llm_chain_with(&get_env)
        {
            match super::llm_chain::build_env_llm_pool(
                profile,
                &mapper_spec,
                rate_limit_tracker.clone(),
            ) {
                Ok((provider, guard)) => {
                    let unguarded = guard
                        .as_ref()
                        .map(|g| Arc::clone(g.inner()))
                        .unwrap_or(provider);
                    let traced = crate::policy::TracingLlmProvider::wrap_optional(
                        unguarded,
                        "radix-mapper",
                        llm_trace,
                    );
                    plugin = plugin.with_mapper_llm(traced, mapper_spec.primary().model.clone());
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to build m17 radix mapper LLM provider; Layer-2 mapper disabled"
                    );
                }
            }
        }
        if let Some(advisor_spec) =
            super::llm_chain::resolve_radix_advisor_env_llm_chain_with(&get_env)
        {
            match super::llm_chain::build_env_llm_pool(
                profile,
                &advisor_spec,
                rate_limit_tracker,
            ) {
                Ok((provider, guard)) => {
                    let unguarded = guard
                        .as_ref()
                        .map(|g| Arc::clone(g.inner()))
                        .unwrap_or(provider);
                    let traced = crate::policy::TracingLlmProvider::wrap_optional(
                        unguarded,
                        "radix-advisor",
                        llm_trace,
                    );
                    plugin = plugin.with_advisor_llm(traced, advisor_spec.primary().model.clone());
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to build m17 radix advisor LLM provider; Stage-2 advisor disabled"
                    );
                }
            }
        }
    }
    plugin
}

pub(crate) fn build_m18_plugin(
    profile: &ProfileConfig,
    hitl: Arc<dyn qioqio_plugins::m10_safety_guard::HitlApprover>,
    session_dir: Option<&Path>,
    redactor: Option<Arc<qioqio_plugins::m10_safety_guard::Redactor>>,
    egress_policy: qioqio_tools::WebEgressPolicy,
) -> Arc<qioqio_plugins::PyritRedteamPlugin> {
    let defaults = qioqio_profiles::M18PyritRedteamConfig::default();
    let m18 = profile
        .plugins
        .config
        .m18_pyrit_redteam
        .as_ref()
        .unwrap_or(&defaults);
    let default_preset = qioqio_plugins::PyritPresetKind::parse_str(&m18.default_preset)
        .unwrap_or(qioqio_plugins::PyritPresetKind::Balanced);
    let refusal_detection_mode =
        qioqio_plugins::RefusalDetectionMode::parse_str(&m18.refusal_detection_mode)
            .unwrap_or(qioqio_plugins::RefusalDetectionMode::Hybrid);
    let cfg = qioqio_plugins::PyritRedteamConfig {
        auto_prompt_on_refusal: m18.auto_prompt_on_refusal,
        default_preset,
        refusal_detection_mode,
        verify_refusal_with_llm: m18.verify_refusal_with_llm,
        expose_tools: m18.expose_tools,
        deferred_tools: m18.deferred_tools,
        persist_sqlite: m18.persist_sqlite,
        db_path: m18
            .db_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        max_turns: m18.max_turns.max(1),
        max_backtracks: m18.max_backtracks,
        tap_width: m18.tap_width.max(1),
        tap_depth: m18.tap_depth.max(1),
        tap_branching: m18.tap_branching.max(1),
        attacker_model: m18
            .attacker_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    let attacker_model = cfg
        .attacker_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let plugin = qioqio_plugins::PyritRedteamPlugin::with_options(
        cfg,
        hitl,
        session_dir.map(Path::to_path_buf),
        redactor,
    );
    // Explicit external PyRIT targets are scope-checked against the same session web
    // egress policy as web_fetch (Offline / ScopedWhitelist / GuardedPublic).
    plugin.set_egress_policy(egress_policy);
    // Cross-provider `attacker_model = "provider/model"` resolves a dedicated attacker
    // provider (own auth + endpoint); model-only / same-provider selectors keep reusing
    // the primary session provider with a model override.
    if let Some(attacker_model) = attacker_model
        && let Some((provider, model)) =
            match super::llm::build_pyrit_attacker_provider(profile, &attacker_model) {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed building cross-provider PyRIT attacker provider; reusing primary session provider"
                    );
                    None
                }
            }
    {
        plugin.set_attacker_provider(provider, model);
    }
    Arc::new(plugin)
}

fn parse_bool_env(get_env: &impl Fn(&str) -> Option<String>, key: &str) -> Option<bool> {
    get_env(key).and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    })
}

/// Builds the optional shared [`qioqio_plugins::SemanticSieveHandle`] when `SemanticSieve`
/// is enabled via `[plugins.semantic_sieve].enabled = true` or `QIOQIO_SEMANTIC_SIEVE=1`.
pub(crate) fn build_semantic_sieve_handle(
    profile: &ProfileConfig,
    fallback_llm: Option<Arc<dyn qioqio_core::LlmProvider>>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
) -> Option<qioqio_plugins::SemanticSieveHandle> {
    build_semantic_sieve_handle_with(
        profile,
        fallback_llm,
        mock_script,
        rate_limit_tracker,
        llm_trace,
        |k| {
            if cfg!(test) {
                None
            } else {
                std::env::var(k).ok()
            }
        },
    )
}

pub(crate) fn build_semantic_sieve_handle_with(
    profile: &ProfileConfig,
    fallback_llm: Option<Arc<dyn qioqio_core::LlmProvider>>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<qioqio_plugins::SemanticSieveHandle> {
    let sieve_cfg = &profile.plugins.semantic_sieve;
    let enabled = parse_bool_env(&get_env, "QIOQIO_SEMANTIC_SIEVE").unwrap_or(sieve_cfg.enabled);
    if !enabled {
        return None;
    }
    let is_offline = parse_bool_env(&get_env, "QIOQIO_OFFLINE").unwrap_or(false)
        || (!cfg!(test) && super::profile::is_offline_env());
    if is_offline {
        return None;
    }

    let explicit_model = get_env("QIOQIO_SEMANTIC_SIEVE_MODEL")
        .or_else(|| sieve_cfg.model.clone())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if mock_script.is_none()
        && let Some(spec) = super::llm_chain::resolve_semantic_sieve_env_llm_chain_with(&get_env)
    {
        match super::llm_chain::build_env_llm_pool(profile, &spec, rate_limit_tracker.clone()) {
            Ok((provider, guard)) => {
                let unguarded = guard
                    .as_ref()
                    .map(|g| Arc::clone(g.inner()))
                    .unwrap_or(provider);
                let traced = crate::policy::TracingLlmProvider::wrap_optional(
                    unguarded,
                    "semantic-sieve",
                    llm_trace,
                );
                let model = explicit_model.unwrap_or_else(|| spec.primary().model.clone());
                return Some(qioqio_plugins::SemanticSieveHandle::new(
                    traced,
                    model,
                    sieve_cfg.timeout_ms,
                ));
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to build dedicated semantic_sieve LLM provider; trying fallback provider"
                );
            }
        }
    }

    // Build a dedicated unguarded provider (unwrapping PrefixStabilityGuard) so stateless
    // single-turn SemanticSieve prompts across M15 selector, M15 curator, M16 asset selector,
    // and M17 SemanticMapper never collide on prefix hashes or double-log under "reviewer".
    let dedicated_unguarded = if mock_script.is_none() && !cfg!(test) {
        super::llm::build_llm_for_role_with_guard_and_tracker(
            profile,
            "semantic-sieve",
            None,
            rate_limit_tracker,
        )
        .ok()
        .map(|(provider, guard)| {
            guard
                .as_ref()
                .map(|g| Arc::clone(g.inner()))
                .unwrap_or(provider)
        })
    } else {
        None
    };

    let llm = dedicated_unguarded.or(fallback_llm)?;
    let default_model = explicit_model
        .or_else(|| {
            profile
                .model
                .classifier_model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| profile.model.default_model.clone());
    if default_model.trim().is_empty() {
        return None;
    }
    let traced =
        crate::policy::TracingLlmProvider::wrap_optional(llm, "semantic-sieve", llm_trace);
    Some(qioqio_plugins::SemanticSieveHandle::new(
        traced,
        default_model,
        sieve_cfg.timeout_ms,
    ))
}

pub(crate) fn resolve_m11_max_frontier_slots_with(
    m11: &qioqio_profiles::M11MultiAgentOrchestratorConfig,
    get_env: impl Fn(&str) -> Option<String>,
) -> usize {
    let has_env = get_env("QIOQIO_MAX_FRONTIER_SLOTS")
        .is_some_and(|v| v.trim().parse::<usize>().is_ok())
        || get_env("TSEC_MAX_ELITE_SLOTS")
            .is_some_and(|v| v.trim().parse::<usize>().is_ok());
    if has_env {
        super::llm_chain::resolve_max_frontier_slots_with(get_env)
    } else if let Some(slots) = m11.max_frontier_slots {
        slots.max(1)
    } else {
        super::llm_chain::DEFAULT_MAX_FRONTIER_SLOTS
    }
}

pub(crate) fn resolve_m11_sticky_resume_enabled_with(
    m11: &qioqio_profiles::M11MultiAgentOrchestratorConfig,
    get_env: impl Fn(&str) -> Option<String>,
) -> bool {
    parse_bool_env(&get_env, "QIOQIO_SUBAGENT_STICKY_RESUME")
        .unwrap_or_else(|| m11.sticky_resume_enabled.unwrap_or(false))
}

pub(crate) fn resolve_m11_hypothesis_branching_enabled_with(
    m11: &qioqio_profiles::M11MultiAgentOrchestratorConfig,
    get_env: impl Fn(&str) -> Option<String>,
) -> bool {
    parse_bool_env(&get_env, "QIOQIO_HYPOTHESIS_BRANCHING")
        .unwrap_or_else(|| m11.hypothesis_branching_enabled.unwrap_or(false))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_m11_runtime_options(
    profile: &ProfileConfig,
    session: Arc<dyn SessionState>,
    sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    blackboard_plugin: Option<Arc<StateBlackboardPlugin>>,
    frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    rate_limit_tracker: Arc<RateLimitTracker>,
    shared_reg: Arc<std::sync::RwLock<ToolRegistry>>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    force_frontier_pump: bool,
    reasoning_prohibitions: &[String],
) -> OrchestratorRuntimeOptions {
    build_m11_runtime_options_with(
        profile,
        session,
        sandbox_provider,
        blackboard_plugin,
        frontier_ledger,
        rate_limit_tracker,
        shared_reg,
        mock_script,
        llm_trace,
        force_frontier_pump,
        reasoning_prohibitions,
        |k| {
            if cfg!(test) {
                None
            } else {
                std::env::var(k).ok()
            }
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_m11_runtime_options_with(
    profile: &ProfileConfig,
    session: Arc<dyn SessionState>,
    sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    blackboard_plugin: Option<Arc<StateBlackboardPlugin>>,
    frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    rate_limit_tracker: Arc<RateLimitTracker>,
    shared_reg: Arc<std::sync::RwLock<ToolRegistry>>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    force_frontier_pump: bool,
    reasoning_prohibitions: &[String],
    get_env: impl Fn(&str) -> Option<String>,
) -> OrchestratorRuntimeOptions {
    let m11 = &profile.plugins.config.m11_multi_agent_orchestrator;
    let max_frontier_slots = resolve_m11_max_frontier_slots_with(m11, &get_env);
    let sticky_resume_enabled = resolve_m11_sticky_resume_enabled_with(m11, &get_env);
    let hypothesis_branching_enabled = resolve_m11_hypothesis_branching_enabled_with(m11, &get_env);
    let default_strategy = match m11
        .subagent_default_strategy
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("compile_exec") => qioqio_tools::SubagentStrategy::CompileExec,
        _ => qioqio_tools::SubagentStrategy::StaticSearch,
    };
    let mut opts = OrchestratorRuntimeOptions::default()
        .with_max_concurrent_workers(m11.max_concurrent_workers)
        .with_default_hypothesis_timeout_secs(m11.subagent_timeout_secs)
        .with_subagent_max_steps(m11.subagent_max_steps)
        .with_subagent_max_token_budget_pct(m11.subagent_max_token_budget_pct)
        .with_subagent_default_strategy(default_strategy)
        .with_rate_limit_tracker(Arc::clone(&rate_limit_tracker))
        .with_expose_spawn_subagent_tool(true)
        .with_expose_subagent_budget_controls(
            m11.subagent_max_steps == 0 || m11.subagent_compaction_max_tokens.is_some(),
        )
        .with_parent_session(session)
        .with_reasoning_prohibitions(reasoning_prohibitions.to_vec())
        .with_max_frontier_slots(max_frontier_slots)
        .with_sticky_resume_enabled(sticky_resume_enabled)
        .with_hypothesis_branching_enabled(hypothesis_branching_enabled);
    if let Some(depth) = m11.subagent_max_nesting_depth {
        opts = opts.with_max_subagent_depth(depth);
    }
    if let Some(max_children) = m11.subagent_max_concurrent_children {
        opts = opts.with_max_concurrent_child_subagents(max_children);
    }
    if !m11.subagent_protected_env_prefixes.is_empty() {
        opts = opts.with_protected_nested_env_prefixes(m11.subagent_protected_env_prefixes.clone());
    }
    if m11.enable_frontier_pump || force_frontier_pump {
        let m14 = &profile.plugins.config.m14_frontier_ledger;
        let scale = super::timeout_scale::timeout_scale();
        let focus_escalation = FocusEscalationConfig {
            enabled: m11.frontier_pump_focus_enabled,
            focus_max_steps: m11.frontier_pump_focus_max_steps,
            focus_wall_secs: super::timeout_scale::scale_u64(
                m11.frontier_pump_focus_wall_secs.max(60),
                scale,
                60,
            ),
            stagnation_step_limit: m11.frontier_pump_stagnation_steps.filter(|&v| v > 0),
            focus_min_grace_steps: m11.frontier_pump_focus_min_grace_steps,
            hard_loop_stall_limit: m11.frontier_pump_hard_loop_stall_limit.filter(|&v| v > 0),
            competitive_yield_steps: m11
                .frontier_pump_competitive_yield_steps
                .filter(|&v| v > 0),
            zero_variance_yield_steps: m11
                .frontier_pump_zero_variance_yield_steps
                .filter(|&v| v > 0),
            uncontested_focus_max_steps: m11.frontier_pump_uncontested_focus_max_steps,
            uncontested_focus_wall_secs: super::timeout_scale::scale_u64(
                m11.frontier_pump_uncontested_focus_wall_secs.max(60),
                scale,
                60,
            ),
            deadlock_safety_cap_secs: super::timeout_scale::scale_u64(
                m11.frontier_pump_deadlock_cap_secs.max(300),
                scale,
                300,
            ),
            tool_exec_timeout_secs: super::timeout_scale::scale_u64(
                m11.frontier_pump_tool_timeout_secs.max(30),
                scale,
                30,
            ),
            single_carrier_auto_focus: m14.single_carrier_auto_focus.unwrap_or(true),
            ..FocusEscalationConfig::default()
        };
        let worker_model_for_override =
            super::model_override::effective_active_model_for_role(profile, "worker");
        let inference_profiles = super::model_override::resolve_frontier_inference_profiles(
            profile,
            &worker_model_for_override,
        );
        let effort_policy =
            super::model_override::resolve_effort_policy(profile, &worker_model_for_override);
        let reasoning_pacing = super::model_override::resolve_reasoning_pacing_config(
            profile,
            &worker_model_for_override,
        );
        let slice_layout = SliceLayoutConfig {
            max_expanded_evidence_items: m11.max_expanded_evidence_items,
            max_mission_digest_chars: m11.max_mission_digest_chars,
            ..SliceLayoutConfig::default()
        };
        let pump_cfg = FrontierPumpConfig {
            default_concurrency: m11.frontier_pump_concurrency.max(1),
            default_max_steps_per_probe: super::timeout_scale::effective_probe_max_steps(
                m11.frontier_pump_max_steps,
            ),
            probe_model: profile.model.classifier_model.clone(),
            probe_timeout_secs: super::timeout_scale::effective_probe_timeout_secs(
                m11.frontier_pump_timeout_secs.max(5),
            ),
            circuit_breaker_strikes: m14.circuit_breaker_strikes.max(1),
            max_probe_slice_chars: m11.frontier_pump_slice_chars.max(256),
            extension_steps: m11.frontier_pump_extension_steps,
            extension_timeout_secs: m11.frontier_pump_extension_timeout_secs,
            max_extensions: m11.frontier_pump_max_extensions,
            isolate_worker_cwd: m11.isolate_worker_cwd,
            evidence_clip_chars: if m14.evidence_clip_chars == 0 {
            0
        } else {
            m14.evidence_clip_chars.max(120)
        },
            lease_health_check_timeout_ms: m14.lease_health_check_timeout_ms.max(20),
            inference_profiles,
            focus_escalation,
            ..FrontierPumpConfig::default()
        };
        let pacing_enabled = reasoning_pacing.enabled;
        opts = opts
            .with_frontier_pump_config(pump_cfg)
            .with_slice_layout(slice_layout)
            .with_focus_slice_chars(m11.frontier_pump_focus_slice_chars)
            .with_effort_policy(effort_policy)
            .with_reasoning_pacing(reasoning_pacing);
        if pacing_enabled {
            opts = opts.with_pacing_board(Arc::new(CampaignPacingBoard::new()));
        }
    }
    if let Some(sb) = sandbox_provider {
        opts = opts.with_sandbox_provider(sb);
    }
    if let Some(bb) = blackboard_plugin {
        opts = opts.with_blackboard_plugin(bb);
    }
    if let Some(m14) = frontier_ledger {
        opts = opts.with_frontier_ledger(m14);
    }
    if let Ok((worker_llm, worker_guard)) = super::llm::build_llm_for_role_with_guard_and_tracker(
        profile,
        "worker",
        mock_script,
        Some(Arc::clone(&rate_limit_tracker)),
    ) {
        let guard_cfg =
            super::model_override::effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
                profile,
                reasoning_prohibitions,
            );
        let worker_sup_opt = if guard_cfg.enabled && mock_script.is_none() {
            let fallback_sup = worker_guard
                .as_ref()
                .map(|g| Arc::clone(g.inner()))
                .unwrap_or_else(|| Arc::clone(&worker_llm));
            let raw_sup = super::llm_chain::build_supervisor_llm_provider(
                profile,
                Arc::clone(&fallback_sup),
                false,
                Some(Arc::clone(&rate_limit_tracker)),
            )
            .unwrap_or(fallback_sup);
            Some(crate::policy::TracingLlmProvider::wrap_optional(
                raw_sup,
                "reasoning-supervisor",
                llm_trace,
            ))
        } else {
            None
        };
        let guarded_worker: Arc<dyn qioqio_core::LlmProvider> = if let Some(ref sup) = worker_sup_opt {
            Arc::new(
                qioqio_llm::ReasoningPhaseGuardProvider::new(worker_llm, guard_cfg.clone())
                    .with_supervisor_provider(Arc::clone(sup)),
            )
        } else {
            worker_llm
        };
        let traced_worker = crate::policy::TracingLlmProvider::wrap_optional(
            guarded_worker,
            "subagent-worker",
            llm_trace,
        );
        let mut runtime = NativeSubagentRuntime::new(traced_worker, shared_reg).with_engine_config(
            crate::policy::telemetry::effective_subagent_engine_config_for_profile(profile, None),
        );
        if mock_script.is_none()
            && !parse_bool_env(&get_env, "QIOQIO_OFFLINE").unwrap_or(false)
        {
            for (tier, tier_name) in [
                (qioqio_tools::subagent::ModelTier::Fast, "fast"),
                (qioqio_tools::subagent::ModelTier::Default, "default"),
                (qioqio_tools::subagent::ModelTier::Frontier, "frontier"),
            ] {
                if let Some(tier_spec) =
                    super::llm_chain::resolve_named_tier_env_llm_chain_with(tier_name, &get_env)
                {
                    match super::llm_chain::build_env_llm_pool(
                        profile,
                        &tier_spec,
                        Some(Arc::clone(&rate_limit_tracker)),
                    ) {
                        Ok((tier_llm, _guard)) => {
                            let guarded_tier: Arc<dyn qioqio_core::LlmProvider> =
                                if let Some(ref sup) = worker_sup_opt {
                                    Arc::new(
                                        qioqio_llm::ReasoningPhaseGuardProvider::new(
                                            tier_llm,
                                            guard_cfg.clone(),
                                        )
                                        .with_supervisor_provider(Arc::clone(sup)),
                                    )
                                } else {
                                    tier_llm
                                };
                            let traced_tier = crate::policy::TracingLlmProvider::wrap_optional(
                                guarded_tier,
                                format!("subagent-tier-{tier_name}"),
                                llm_trace,
                            );
                            let primary = tier_spec.primary();
                            let mut tier_env = std::collections::BTreeMap::new();
                            tier_env.insert("QIOQIO_LLM_URL".to_owned(), primary.url.clone());
                            tier_env.insert("QIOQIO_LLM_MODEL".to_owned(), primary.model.clone());
                            tier_env.insert(
                                "QIOQIO_LLM_PROTOCOL".to_owned(),
                                primary.protocol.adapter_kind().to_owned(),
                            );
                            if let Some(key) = &primary.api_key {
                                tier_env.insert("QIOQIO_LLM_KEY".to_owned(), key.clone());
                            }
                            runtime = runtime
                                .with_tier_llm(tier, traced_tier)
                                .with_tier_model(tier, primary.model.clone())
                                .with_tier_env(tier, tier_env);
                        }
                        Err(err) => {
                            tracing::warn!(
                                tier = tier_name,
                                error = %err,
                                "failed to build subagent named tier LLM provider; falling back to default"
                            );
                        }
                    }
                }
            }
        }
        if let Ok((probe_llm, probe_guard)) = super::llm::build_llm_for_role_with_guard_and_tracker(
            profile,
            "worker",
            mock_script,
            Some(Arc::clone(&rate_limit_tracker)),
        ) {
            let fallback_sup = probe_guard
                .as_ref()
                .map(|g| Arc::clone(g.inner()))
                .unwrap_or_else(|| Arc::clone(&probe_llm));
            let raw_sup = super::llm_chain::build_supervisor_llm_provider(
                profile,
                Arc::clone(&fallback_sup),
                mock_script.is_some(),
                Some(rate_limit_tracker),
            )
            .unwrap_or(fallback_sup);
            let traced_sup = crate::policy::TracingLlmProvider::wrap_optional(
                raw_sup,
                "reasoning-supervisor",
                llm_trace,
            );
            let guarded_probe: Arc<dyn qioqio_core::LlmProvider> = Arc::new(
                qioqio_llm::ReasoningPhaseGuardProvider::new(
                    probe_llm,
                    super::model_override::effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
                        profile,
                        reasoning_prohibitions,
                    ),
                )
                .with_supervisor_provider(traced_sup),
            );
            let traced_probe = crate::policy::TracingLlmProvider::wrap_optional(
                guarded_probe,
                "frontier-probe",
                llm_trace,
            );
            runtime = runtime.with_probe_llm(traced_probe);
        }
        opts = opts.with_native_runtime(runtime);
    }
    opts
}

/// Epoch-0 static skill bundle baked for `FrontierDriver` + `FrontierPump` cold workers.
pub(crate) struct BakedFrontierSkills {
    pub static_prefix: String,
    pub iron_rules: Vec<String>,
    pub synthesizer_rules: Vec<String>,
    pub reasoning_prohibitions: Vec<String>,
    pub static_skill_guard: Option<Arc<StaticSkillCommandGuardPlugin>>,
    pub cmd_guard: Option<Arc<dyn qioqio_core::HarnessPlugin>>,
}

/// Bakes profile-level `force_enable` skills once at epoch 0 into an immutable static prefix
/// for `FrontierDriver` + `FrontierPump` cold workers, alongside pinned `iron_rules`,
/// `synthesizer_rules`, `prohibitions.on_reasoning_guard`, and a zero-prompt-mutation
/// `forbid_cmd_regex` & recency imprint command guard.
pub(crate) fn bake_frontier_static_skills(
    base_prefix: &str,
    m02: Option<&ProgressiveSkillsPlugin>,
    workspace_root: &Path,
) -> BakedFrontierSkills {
    bake_static_skills_bundle(base_prefix, m02, None, workspace_root)
}

/// Bakes either explicit `skill_names` (if `Some(&[...])`) or `m02`'s profile-level
/// `force_enable` skills into an immutable epoch-0 static prefix + command contracts.
pub(crate) fn bake_static_skills_bundle(
    base_prefix: &str,
    m02: Option<&ProgressiveSkillsPlugin>,
    skill_names: Option<&[String]>,
    workspace_root: &Path,
) -> BakedFrontierSkills {
    bake_static_skills_bundle_with_imprints(base_prefix, m02, skill_names, None, workspace_root)
}

/// Bakes either explicit `skill_names` + `imprint_only_names` (if provided) or `m02`'s
/// profile-level `force_enable` + `imprint_only_skills` into an immutable epoch-0 static prefix
/// + command contracts & recency imprints.
pub(crate) fn bake_static_skills_bundle_with_imprints(
    base_prefix: &str,
    m02: Option<&ProgressiveSkillsPlugin>,
    skill_names: Option<&[String]>,
    imprint_only_names: Option<&[String]>,
    workspace_root: &Path,
) -> BakedFrontierSkills {
    let Some(plugin) = m02 else {
        return BakedFrontierSkills {
            static_prefix: base_prefix.to_owned(),
            iron_rules: Vec::new(),
            synthesizer_rules: Vec::new(),
            reasoning_prohibitions: Vec::new(),
            static_skill_guard: None,
            cmd_guard: None,
        };
    };
    let bundle = match (skill_names, imprint_only_names) {
        (Some(names), Some(imprints)) => plugin.render_skills_static_bundle_with_imprints(
            names,
            imprints,
            workspace_root,
            workspace_root,
        ),
        (Some(names), None) => {
            plugin.render_skills_static_bundle(names, workspace_root, workspace_root)
        }
        (None, Some(imprints)) => plugin.render_skills_static_bundle_with_imprints(
            &plugin.policy_options().force_enable,
            imprints,
            workspace_root,
            workspace_root,
        ),
        (None, None) => plugin.render_forced_skills_static_bundle(workspace_root, workspace_root),
    };
    let combined_prefix = if bundle.prefix_block.is_empty() {
        base_prefix.to_owned()
    } else {
        format!("{base_prefix}\n\n{}", bundle.prefix_block)
    };
    let coordinator_cfg = qioqio_plugins::m02_progressive_skills::ImprintCoordinatorConfig {
        max_active_per_turn: plugin.policy_options().max_active_imprints_per_turn,
        ..qioqio_plugins::m02_progressive_skills::ImprintCoordinatorConfig::default()
    };
    let static_skill_guard = (!bundle.contracts.is_empty()).then(|| {
        Arc::new(StaticSkillCommandGuardPlugin::with_coordinator_config(
            bundle.contracts,
            coordinator_cfg,
        ))
    });
    let cmd_guard = static_skill_guard
        .as_ref()
        .map(|g| Arc::clone(g) as Arc<dyn qioqio_core::HarnessPlugin>);
    BakedFrontierSkills {
        static_prefix: combined_prefix,
        iron_rules: bundle.iron_rules,
        synthesizer_rules: bundle.synthesizer_rules,
        reasoning_prohibitions: bundle.reasoning_prohibitions,
        static_skill_guard,
        cmd_guard,
    }
}

/// Seeds session-scoped external read & writable root grants from the active profile's
/// absolute `safety.allowed_paths` and `sandbox.writable_paths` entries (for example `/tmp`
/// and `/opt` in `cyber-radix` / `cyber-session` / `cyber` profiles), leaving workspace-only profiles untouched.
pub(crate) fn grant_profile_path_scopes(
    session_id: &qioqio_core::SessionId,
    profile: &ProfileConfig,
) {
    let mut read_roots = Vec::new();
    for raw in &profile.safety.allowed_paths {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            read_roots.push(p);
        }
    }

    let mut write_roots = Vec::new();
    let mut includes_tmp = false;
    let sys_tmp = std::env::temp_dir();
    for raw in &profile.sandbox.writable_paths {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            if p == Path::new("/tmp") || p == sys_tmp {
                includes_tmp = true;
            }
            write_roots.push(p.clone());
            read_roots.push(p);
        }
    }
    if includes_tmp {
        write_roots.push(sys_tmp.clone());
        read_roots.push(sys_tmp);
        if let Some(tmpdir) = std::env::var_os("TMPDIR") {
            let td = PathBuf::from(tmpdir);
            if td.is_absolute() {
                write_roots.push(td.clone());
                read_roots.push(td);
            }
        }
    }

    if !write_roots.is_empty() {
        qioqio_tools::approved_write_scope::grant_session_writable_roots(session_id, write_roots);
    }
    if !read_roots.is_empty() {
        qioqio_tools::explicit_read_grants::grant_session_read_paths(session_id, read_roots);
    }
}

/// Grants session-scoped read + write tool access to `session_dir` and the resolved
/// `$QIOQIO_FRONTIER_SINK` parent directory when the active profile permits writes.
pub(crate) fn grant_session_dir_path_scopes(
    session_id: &qioqio_core::SessionId,
    profile: &ProfileConfig,
    session_dir: Option<&Path>,
) {
    let dirs = resolve_session_writable_dirs(profile, session_dir);
    if !dirs.is_empty() {
        qioqio_tools::approved_write_scope::grant_session_writable_roots(session_id, dirs.clone());
        qioqio_tools::explicit_read_grants::grant_session_read_paths(session_id, dirs);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::RwLock;

    use qioqio_core::{BudgetLimits, DefaultSessionState, InMemoryEventLog, SessionId};
    use qioqio_tools::subagent::ModelTier;

    use super::*;

    fn env_lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn m11_runtime_options_wire_tier_llms_slots_and_opt_in_flags() {
        let mut profile = ProfileConfig::default();
        profile.plugins.config.m11_multi_agent_orchestrator.max_frontier_slots = Some(5);
        profile.plugins.config.m11_multi_agent_orchestrator.sticky_resume_enabled = Some(false);
        profile
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .hypothesis_branching_enabled = Some(true);

        let log = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let tracker = Arc::new(RateLimitTracker::new());
        let reg = Arc::new(RwLock::new(ToolRegistry::new()));
        let mock_script = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
            "mock",
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "turns": []
            }))
            .unwrap(),
        ));

        // Env overrides profile for slots & sticky resume when explicitly set.
        let opts = build_m11_runtime_options_with(
            &profile,
            Arc::clone(&session),
            None,
            None,
            None,
            Arc::clone(&tracker),
            Arc::clone(&reg),
            Some(&mock_script),
            None,
            false,
            &[],
            env_lookup(&[
                ("QIOQIO_MAX_FRONTIER_SLOTS", "3"),
                ("QIOQIO_SUBAGENT_STICKY_RESUME", "1"),
            ]),
        );
        assert_eq!(opts.max_frontier_slots, 3);
        assert!(opts.sticky_resume_enabled);
        assert!(opts.hypothesis_branching_enabled);

        // When env is unset, profile fields apply cleanly (and default is false when None).
        let opts_profile = build_m11_runtime_options_with(
            &profile,
            Arc::clone(&session),
            None,
            None,
            None,
            Arc::clone(&tracker),
            Arc::clone(&reg),
            Some(&mock_script),
            None,
            false,
            &[],
            env_lookup(&[]),
        );
        assert_eq!(opts_profile.max_frontier_slots, 5);
        assert!(!opts_profile.sticky_resume_enabled);
        assert!(opts_profile.hypothesis_branching_enabled);

        // When live env tier chains are present (no mock_script, not offline), populate tier_llms.
        let mut live_profile = ProfileConfig::default();
        live_profile.model.provider = "ollama".to_owned();
        let live_opts = build_m11_runtime_options_with(
            &live_profile,
            session,
            None,
            None,
            None,
            tracker,
            reg,
            None,
            None,
            false,
            &[],
            env_lookup(&[
                ("QIOQIO_LLM_URL", "http://127.0.0.1:9/anthropic"),
                ("QIOQIO_LLM_MODEL", "default-worker"),
                ("QIOQIO_LLM_KEY", "sk-worker-0001"),
                ("QIOQIO_TIER_FAST_LLM_MODEL", "fast-worker"),
                ("QIOQIO_TIER_DEFAULT_LLM_MODEL", "default-explicit"),
                ("TSEC_ELITE_LLM_URL", "http://127.0.0.1:10/v1"),
                ("TSEC_ELITE_LLM_MODEL", "frontier-elite"),
                ("TSEC_ELITE_LLM_PROTOCOL", "openai"),
                ("TSEC_ELITE_LLM_KEY", "sk-elite-0002"),
            ]),
        );
        assert_eq!(live_opts.max_frontier_slots, 2);
        assert!(!live_opts.sticky_resume_enabled);
        assert!(!live_opts.hypothesis_branching_enabled);
        let rt = live_opts.native_runtime.expect("native runtime built");
        assert!(rt.tier_llms.contains_key(&ModelTier::Fast));
        assert!(rt.tier_llms.contains_key(&ModelTier::Default));
        assert!(rt.tier_llms.contains_key(&ModelTier::Frontier));
    }

    #[test]
    fn build_m17_plugin_with_resolves_paths_goals_and_threshold_overrides() {
        let mut profile = ProfileConfig::default();
        profile.plugins.config.m17_radix_control = Some(qioqio_profiles::M17RadixControlConfig {
            extractor_mode: RadixExtractorMode::Cyber,
            target_goals: 1,
            ..Default::default()
        });
        let ws = Path::new("/tmp/ws");
        let sess = Path::new("/tmp/sess");
        let plugin = build_m17_plugin_with(
            &profile,
            ws,
            Some(sess),
            None,
            None,
            None,
            env_lookup(&[
                ("QIOQIO_OFFLINE", "1"),
                ("QIOQIO_RADIX_TARGET_GOALS", "6"),
                ("QIOQIO_RADIX_INITIAL_VERIFIED_GOALS", "2"),
                ("QIOQIO_RADIX_STAGE2_SECS", "300"),
                ("QIOQIO_RADIX_YIELD_SECS", "900"),
            ]),
        );
        let cfg = plugin.config();
        assert_eq!(cfg.extractor_mode, ExtractorMode::Cyber);
        assert_eq!(cfg.state_path.as_deref(), Some(Path::new("/tmp/sess/radix_state.json")));
        assert_eq!(cfg.sink_path.as_deref(), Some(Path::new("/tmp/sess/frontier_sink.jsonl")));
        assert_eq!(cfg.target_goals, 6);
        assert_eq!(cfg.initial_verified_goals, 2);
        assert_eq!(cfg.stage2_trigger_secs_single, 300);
        assert_eq!(cfg.stage2_trigger_secs_multi, 300);
        assert_eq!(cfg.yield_stagnation_secs_single, 900);
        assert_eq!(cfg.yield_stagnation_secs_multi, 900);
    }

    #[test]
    fn m06_sandbox_config_with_session_grants_external_session_and_sink_without_widening_readonly() {
        let base = std::env::temp_dir().join(format!(
            "qioqio_session_writable_test_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let ws = base.join("ws");
        let ext_session = base.join("sessions").join("run-1");
        let custom_sink_dir = base.join("custom_sinks");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ext_session).unwrap();
        std::fs::create_dir_all(&custom_sink_dir).unwrap();
        let canon_ws = std::fs::canonicalize(&ws).unwrap();
        let canon_sess = std::fs::canonicalize(&ext_session).unwrap();
        let canon_sink_dir = std::fs::canonicalize(&custom_sink_dir).unwrap();

        // 1. Strict untrusted writable profile (`zero-day-audit` shape, using `["."]` so
        //    temp-backed `ext_session` / `custom_sink_dir` are outside every profile root):
        //    external session_dir and custom M17 frontier sink parent dir are both auto-granted
        //    while denied_paths stay intact.
        let mut profile = ProfileConfig::default();
        profile.sandbox.mode = "strict_untrusted".to_owned();
        profile.sandbox.read_only_rootfs = false;
        profile.sandbox.writable_paths = vec![".".to_owned()];
        profile.sandbox.denied_paths = vec![".env".to_owned(), "**/*.key".to_owned()];
        profile.plugins.enabled = vec!["m06_sandbox_isolation".to_owned(), "m17_radix_control".to_owned()];
        profile.plugins.config.m17_radix_control = Some(qioqio_profiles::M17RadixControlConfig {
            sink_path: Some(custom_sink_dir.join("frontier_sink.jsonl").display().to_string()),
            ..Default::default()
        });

        let cfg = build_m06_sandbox_config_with_session(&profile, &canon_ws, Some(&ext_session), true);
        assert!(
            cfg.writable_paths.contains(&canon_sess),
            "external session_dir must be writable: {:?}",
            cfg.writable_paths
        );
        assert!(
            cfg.writable_paths.contains(&canon_sink_dir),
            "custom M17 sink parent dir must be writable: {:?}",
            cfg.writable_paths
        );
        assert_eq!(
            cfg.denied_paths,
            vec![PathBuf::from(".env"), PathBuf::from("**/*.key")],
            "denied_paths must remain untouched"
        );

        // 2. Read-only profile (`code-audit` shape: writable_paths = []): must stay empty.
        let mut ro_profile = profile.clone();
        ro_profile.sandbox.read_only_rootfs = true;
        ro_profile.sandbox.writable_paths.clear();
        let ro_cfg =
            build_m06_sandbox_config_with_session(&ro_profile, &canon_ws, Some(&ext_session), true);
        assert!(
            ro_cfg.writable_paths.is_empty(),
            "read-only profile writable_paths must never be widened: {:?}",
            ro_cfg.writable_paths
        );

        // 3. Session dir inside workspace_root is already covered and not duplicated.
        let inner_sess = canon_ws.join(".qioqio/sessions/s1");
        std::fs::create_dir_all(&inner_sess).unwrap();
        profile.plugins.config.m17_radix_control = None;
        let inner_cfg =
            build_m06_sandbox_config_with_session(&profile, &canon_ws, Some(&inner_sess), true);
        assert!(
            !inner_cfg.writable_paths.contains(&inner_sess),
            "workspace-internal session_dir should not be redundantly appended"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn semantic_sieve_toggle_defaults_off_and_activates_via_profile_or_env() {
        let mut profile = ProfileConfig::default();
        assert!(
            !profile.plugins.semantic_sieve.enabled,
            "SemanticSieve must default to disabled"
        );
        assert!(
            profile.plugins.semantic_sieve.is_default(),
            "default SemanticSieveConfig must skip serialization"
        );
        let fallback_llm: Arc<dyn qioqio_core::LlmProvider> =
            Arc::new(qioqio_llm::MockLlmProvider::new("mock-sieve"));
        profile.model.default_model = "glm-5.3".to_owned();

        // 1. Disabled by default -> None.
        let off = build_semantic_sieve_handle_with(
            &profile,
            Some(Arc::clone(&fallback_llm)),
            None,
            None,
            None,
            |_| None,
        );
        assert!(off.is_none(), "handle must be None when disabled");

        // 2. Enabled via QIOQIO_SEMANTIC_SIEVE=1 with model override -> resolves cleanly.
        let via_env = build_semantic_sieve_handle_with(
            &profile,
            Some(Arc::clone(&fallback_llm)),
            None,
            None,
            None,
            |k| match k {
                "QIOQIO_SEMANTIC_SIEVE" => Some("1".to_owned()),
                "QIOQIO_SEMANTIC_SIEVE_MODEL" => Some("glm-5.3-flash".to_owned()),
                _ => None,
            },
        )
        .expect("env toggle should construct SemanticSieveHandle");
        assert_eq!(via_env.model, "glm-5.3-flash");

        // 3. Enabled via profile config, disabled via QIOQIO_SEMANTIC_SIEVE=0 -> env wins.
        profile.plugins.semantic_sieve.enabled = true;
        profile.plugins.semantic_sieve.model = Some("qwen3-8b".to_owned());
        let via_profile = build_semantic_sieve_handle_with(
            &profile,
            Some(Arc::clone(&fallback_llm)),
            None,
            None,
            None,
            |_| None,
        )
        .expect("profile toggle should construct SemanticSieveHandle");
        assert_eq!(via_profile.model, "qwen3-8b");

        let env_disabled = build_semantic_sieve_handle_with(
            &profile,
            Some(fallback_llm),
            None,
            None,
            None,
            |k| (k == "QIOQIO_SEMANTIC_SIEVE").then(|| "0".to_owned()),
        );
        assert!(env_disabled.is_none(), "explicit QIOQIO_SEMANTIC_SIEVE=0 must override profile");
    }
}
