use std::path::{Path, PathBuf};
use std::sync::Arc;

use ipnet::IpNet;
use qioqio_core::{SandboxKind, SandboxProvider, SessionState, ToolRegistry, WorktreeMergeQueue};
use qioqio_llm::RateLimitTracker;
use qioqio_plugins::m04_state_blackboard::StateBlackboardPlugin;
use qioqio_plugins::m06_sandbox_isolation::SandboxIsolationConfig;
use qioqio_plugins::m07_deterministic_verifier::VerifierCommand;
use qioqio_plugins::m08_clean_critic::{CleanCriticConfig, Rubric, RubricCriterion};
use qioqio_plugins::m09_model_router::{ModelRouterConfig, StageRouteConfig, WorkflowStage};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    NativeSubagentRuntime, OrchestratorRuntimeOptions,
};
use qioqio_plugins::m13_output_compressor::{
    OutputCompressorConfig, OutputCompressorPlugin, SlotClockConfig,
};
use qioqio_profiles::{M07DeterministicVerifierConfig, NetworkPolicy, ProfileConfig};
use qioqio_sandbox::{
    DockerConfig, DockerProvider, GitWorktreeProvider, LocalProcessProvider, LocalSandboxConfig,
    OsNetworkMode, ScopedNetProxy,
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

pub(crate) fn build_local_sandbox_config(profile: &ProfileConfig) -> LocalSandboxConfig {
    let allowed_cidrs = profile
        .safety
        .allowed_cidrs
        .iter()
        .filter_map(|c| c.parse::<IpNet>().ok())
        .collect();
    let network_mode = match profile.safety.network_mode {
        NetworkPolicy::Offline => OsNetworkMode::Offline,
        NetworkPolicy::ScopedWhitelist => OsNetworkMode::ScopedWhitelist {
            allowed_domains: profile.safety.allowed_domains.clone(),
            allowed_cidrs,
        },
        NetworkPolicy::Unrestricted => OsNetworkMode::Unrestricted,
    };
    LocalSandboxConfig {
        fail_closed: profile.safety.fail_closed,
        network_mode,
        force_unsupported_for_test: false,
    }
}

pub(crate) fn build_sandbox_provider(profile: &ProfileConfig) -> SandboxComponents {
    let (provider, mq, _) = build_sandbox_provider_with_proxy(profile);
    (provider, mq)
}

pub(crate) fn build_sandbox_provider_with_proxy(
    profile: &ProfileConfig,
) -> SandboxWithProxyComponents {
    match profile.sandbox.kind {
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
            || m08.verify_citations);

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
    }
}

pub(crate) fn build_m06_sandbox_config(
    profile: &ProfileConfig,
    workspace_root: &Path,
    teardown_on_exit: bool,
) -> SandboxIsolationConfig {
    let m06 = &profile.plugins.config.m06_sandbox_isolation;
    let target_branch =
        resolve_git_target_branch(workspace_root, &m06.worktree_base_branch);
    let writable_paths = profile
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
    let denied_paths = profile
        .sandbox
        .denied_paths
        .iter()
        .map(PathBuf::from)
        .collect();

    SandboxIsolationConfig {
        kind: profile.sandbox.kind,
        require_sandbox: true,
        strict_kind_match: true,
        writable_paths,
        denied_paths,
        network_allowed: profile.sandbox.network_allowed,
        docker_image: profile.sandbox.docker_image.clone(),
        env_allowlist: profile.sandbox.env_allowlist.clone(),
        read_only_rootfs: profile.sandbox.read_only_rootfs,
        cpu_limit: profile.sandbox.cpu_limit,
        memory_limit_mb: profile.sandbox.memory_limit_mb,
        target_branch,
        auto_merge_on_success: profile.sandbox.worktree_auto_merge,
        teardown_on_exit,
        teardown_on_drop: true,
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

pub(crate) fn build_m13_plugin(profile: &ProfileConfig) -> Arc<OutputCompressorPlugin> {
    let m13 = &profile.plugins.config.m13_output_compressor;
    let mut cfg = OutputCompressorConfig {
        min_compress_bytes: m13.min_compress_bytes,
        min_spill_bytes: m13.min_spill_bytes,
        spill_dir_rel: m13.spill_dir.clone(),
        enable_rtk_bridge: m13.enable_rtk_bridge,
        enable_fingerprint_dedup: m13.enable_fingerprint_dedup,
        terse_worker_mode: m13.terse_worker_mode,
        ..OutputCompressorConfig::default()
    };
    if !m13.enable_dehydrator {
        cfg.enabled_tools.clear();
    }
    let slot_clock = SlotClockConfig {
        enabled: m13.slot_clock_enabled,
        total_budget_secs: Some(profile.safety.budget.max_wall_secs),
        ..SlotClockConfig::default()
    };
    Arc::new(OutputCompressorPlugin::new(cfg).with_slot_clock(slot_clock))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_m11_runtime_options(
    profile: &ProfileConfig,
    session: Arc<dyn SessionState>,
    sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    blackboard_plugin: Option<Arc<StateBlackboardPlugin>>,
    rate_limit_tracker: Arc<RateLimitTracker>,
    shared_reg: Arc<std::sync::RwLock<ToolRegistry>>,
    mock_script: Option<&Arc<crate::mock_script::ScriptedMockLlm>>,
) -> OrchestratorRuntimeOptions {
    let m11 = &profile.plugins.config.m11_multi_agent_orchestrator;
    let mut opts = OrchestratorRuntimeOptions::default()
        .with_max_concurrent_workers(m11.max_concurrent_workers)
        .with_rate_limit_tracker(Arc::clone(&rate_limit_tracker))
        .with_expose_spawn_subagent_tool(true)
        .with_parent_session(session);
    if let Some(sb) = sandbox_provider {
        opts = opts.with_sandbox_provider(sb);
    }
    if let Some(bb) = blackboard_plugin {
        opts = opts.with_blackboard_plugin(bb);
    }
    if let Ok((worker_llm, _)) = super::llm::build_llm_for_role_with_guard_and_tracker(
        profile,
        "worker",
        mock_script,
        Some(rate_limit_tracker),
    ) {
        opts = opts.with_native_runtime(NativeSubagentRuntime::new(worker_llm, shared_reg));
    }
    opts
}
