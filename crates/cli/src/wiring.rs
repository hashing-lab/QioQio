use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use globset::{Glob, GlobSet, GlobSetBuilder};
use ipnet::IpNet;
use qioqio_adapters::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpMcpInjectionMode as AdapterMcpInjectionMode,
    AcpPermissionDecision, AcpPermissionPolicy, AcpPermissionRequest, BlackboardMcpServer,
    GenericCliAdapter, GenericCliConfig, NativeExecutor, NativeExecutorConfig,
    is_safe_permission_request,
};
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardEntry,
    BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery, BlackboardStore,
    CoreError, CoreResult, DefaultSessionState, EngineConfig, EventEnvelope, EventId, EventLog,
    EventPayload, ExecutionContext, ExecutorKind, ExecutorKindTag, ExecutorRegistry, FollowUpTask,
    HarnessPlugin, HookStage, IntentClaim, JsonlTreeEventLog, LlmProvider, PluginManager,
    RunTermination, SandboxHandle, SandboxKind, SandboxProvider, SandboxSpec, SessionId,
    SessionState, SteeringMessage, TaskId, TokenUsage, Tool, ToolRegistry, WorktreeMergeQueue,
};
use qioqio_evals::{
    EvalRunOptions, EvalRunner, EvalSuiteManifest, EvalTrialExecutor, EvalTrialOutcome,
    EvalTrialRequest,
};
use qioqio_llm::{
    EndpointOverride, FailoverConfig, FailoverProviderPool, FailoverTarget, GenaiLlmProvider,
    GenaiProviderConfig, PrefixStabilityGuard,
};
use qioqio_plugins::m01_exact_search::{ExactSearchConfig, ExactSearchPlugin};
use qioqio_plugins::m02_progressive_skills::{ProgressiveSkillsConfig, ProgressiveSkillsPlugin};
use qioqio_plugins::m03_deferred_tools::{DeferredToolsConfig, DeferredToolsPlugin};
use qioqio_plugins::m04_state_blackboard::{
    BlackboardPluginConfig, JsonlGitConfig, JsonlGitStore, SqliteWalStore, StateBlackboardPlugin,
};
use qioqio_plugins::m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin};
use qioqio_plugins::m06_sandbox_isolation::{SandboxIsolationConfig, SandboxIsolationPlugin};
use qioqio_plugins::m07_deterministic_verifier::{
    DeterministicVerifierConfig, DeterministicVerifierPlugin, VerifierCommand,
};
use qioqio_plugins::m08_clean_critic::{
    CleanCriticConfig, CleanCriticPlugin, CriticPanelMember, ReviewArtifact, Rubric,
    RubricCriterion,
};
use qioqio_plugins::m09_model_router::{ModelRouterConfig, ModelRouterPlugin, StageRouteConfig, WorkflowStage};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, HitlApprover, SafetyGuardConfig, SafetyGuardPlugin,
    canonicalize_with_nonexistent_tail, default_sensitive_file_globs,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
};
use qioqio_plugins::m12_temporary_scaffolds::{
    TemporaryScaffoldsConfig, TemporaryScaffoldsPlugin,
};
use qioqio_profiles::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, BlackboardBackend, CORE_DEFAULTS_TOML,
    CliOverrides, M07DeterministicVerifierConfig, NetworkPolicy, ProfileConfig, RecommendInput,
    RoleBinding, TaskRecommender, TopologyKind, deep_merge_toml, strip_unset_sentinels,
};
use qioqio_sandbox::net_proxy::{
    cidr_allowed as sandbox_cidr_allowed, domain_allowed as sandbox_domain_allowed,
};
use qioqio_sandbox::{
    DockerConfig, DockerProvider, GitWorktreeProvider, LocalProcessProvider, LocalSandboxConfig,
    OsNetworkMode,
};
use qioqio_tools::{
    ApplyPatchTool, AstGrepWrapperTool, BashPtyTool, CodeModeConfig, DeferredToolMask,
    HashlineEditTool, ReadTool, ToolScheduler, ToolSearchTool, WriteTool,
};
use regex::Regex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::commands::{
    AgentsArgs, BbArgs, BbMcpArgs, BbSubcommand, EvalArgs, EvalOutputFormat, RecommendArgs,
    RecommendMode, ReplayArgs, RunArgs, TreeArgs,
};
use crate::mock_script::ScriptedMockLlm;
use crate::progress::ProgressReporter;
use crate::policy::{
    ActivePluginContexts, AuditedRgBridgeTool, AutoCommitWorktreeQueue,
    ConditionalCleanCriticPlugin, DeferredToolWrapper, EventEnrichingSession,
    PolicyGuardedCodeModeTool, RubricNormalizingLlm, RuntimePolicyPlugin,
    SafetyObservingDispatcher, ScriptAwareScaffoldsPlugin, StdinHitlApprover,
    ToolSearchBridgeTool, collect_workspace_env_secrets, ensure_qioqio_git_excluded,
    extract_patch_target_paths, parse_policy_uri_or_path, policy_normalize_rule_path,
    policy_path_within_writable, resolve_git_target_branch,
};

pub(crate) const DEFAULT_STATIC_PREFIX: &str = "You are qioqio-harness, an autonomous software engineering, security audit, and multi-agent reasoning harness.";

pub fn resolve_profiles_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    let cwd_profiles = PathBuf::from("profiles");
    if cwd_profiles.join("scenarios").is_dir() {
        return cwd_profiles;
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            let candidate = anc.join("profiles");
            if candidate.join("scenarios").is_dir() {
                return candidate;
            }
        }
    }
    let manifest_profiles = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    if manifest_profiles.join("scenarios").is_dir() {
        return manifest_profiles;
    }
    PathBuf::from("/etc/qioqio-harness/profiles")
}

fn resolve_named_profile_path(
    profiles_dir: &Path,
    subdir: &str,
    name: &str,
) -> Result<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("profile name for {subdir} must not be empty");
    }
    let direct = Path::new(trimmed);
    if direct.is_file() {
        return Ok(direct.to_path_buf());
    }
    let filename = if trimmed.ends_with(".toml") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.toml")
    };
    let candidate = profiles_dir.join(subdir).join(filename);
    if candidate.is_file() {
        return Ok(candidate);
    }
    bail!(
        "unknown {subdir} profile '{name}' (searched '{}')",
        candidate.display()
    );
}

fn read_toml_table(path: &Path) -> Result<toml::Table> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read profile TOML '{}'", path.display()))?;
    let table: toml::Table = toml::from_str(&raw)
        .with_context(|| format!("parse profile TOML '{}'", path.display()))?;
    Ok(table)
}

#[allow(clippy::too_many_arguments)]
pub fn load_effective_profile(
    profiles_dir: &Path,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
) -> Result<ProfileConfig> {
    let mut table = toml::from_str::<toml::Table>(CORE_DEFAULTS_TOML)
        .context("parse embedded CORE_DEFAULTS_TOML")?;

    if let Some(model_name) = model_profile {
        let path = resolve_named_profile_path(profiles_dir, "models", model_name)?;
        let overlay = read_toml_table(&path)?;
        deep_merge_toml(&mut table, &overlay)?;
    }

    if let Some(scenario_name) = scenario_profile {
        let path = resolve_named_profile_path(profiles_dir, "scenarios", scenario_name)?;
        let overlay = read_toml_table(&path)?;
        deep_merge_toml(&mut table, &overlay)?;
    }

    for overlay_path in overlays {
        if !overlay_path.is_file() {
            bail!(
                "profile overlay file '{}' does not exist",
                overlay_path.display()
            );
        }
        let overlay = read_toml_table(overlay_path)?;
        deep_merge_toml(&mut table, &overlay)?;
    }

    if let Some(overrides) = cli_overrides
        && !overrides.is_empty()
    {
        overrides.apply_to_table(&mut table)?;
    }

    let mut root_val = toml::Value::Table(table);
    strip_unset_sentinels(&mut root_val);

    let config: ProfileConfig = root_val
        .try_into()
        .map_err(|e| anyhow!("profile deserialization error: {e}"))?;
    config.validate()?;
    Ok(config)
}

pub(crate) fn parse_sandbox_kind_str(raw: &str) -> Result<SandboxKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(SandboxKind::Local),
        "git_worktree" | "worktree" => Ok(SandboxKind::GitWorktree),
        "docker" => Ok(SandboxKind::Docker),
        other => bail!("unknown sandbox kind '{other}' (expected local, git_worktree, or docker)"),
    }
}

fn parse_topology_kind_str(raw: &str) -> Result<TopologyKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "single" => Ok(TopologyKind::Single),
        "orchestrator_worker" => Ok(TopologyKind::OrchestratorWorker),
        "blackboard_swarm" => Ok(TopologyKind::BlackboardSwarm),
        "group_debate" => Ok(TopologyKind::GroupDebate),
        other => bail!(
            "unknown topology '{other}' (expected single, orchestrator_worker, blackboard_swarm, or group_debate)"
        ),
    }
}

fn build_cli_overrides(args: &RunArgs) -> Result<CliOverrides> {
    let mut ov = CliOverrides {
        model: args.model.clone(),
        provider: args.provider.clone(),
        sandbox: args
            .sandbox
            .as_deref()
            .map(parse_sandbox_kind_str)
            .transpose()?,
        topology: args
            .topology
            .as_deref()
            .map(parse_topology_kind_str)
            .transpose()?,
        max_steps: args.max_steps,
        max_tokens: args.max_tokens,
        max_wall_secs: args.max_wall_secs,
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ops: Vec::new(),
    };
    for expr in &args.set_overrides {
        ov.apply_expr(expr)?;
    }
    for key in &args.unset_overrides {
        ov.unset(key)?;
    }
    Ok(ov)
}

pub(crate) fn is_offline_env() -> bool {
    std::env::var("QIOQIO_OFFLINE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn has_provider_api_key_with(provider: &str, get_env: impl Fn(&str) -> Option<String>) -> bool {
    let key_names: &[&str] = match provider.trim().to_ascii_lowercase().as_str() {
        "anthropic" => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
        "openai" | "codex" => &["OPENAI_API_KEY"],
        "gemini" | "google" => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        "deepseek" => &["DEEPSEEK_API_KEY"],
        "openrouter" | "open_router" => &["OPENROUTER_API_KEY", "OPEN_ROUTER_API_KEY"],
        "groq" => &["GROQ_API_KEY"],
        _ => &[
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "DEEPSEEK_API_KEY",
        ],
    };
    key_names.iter().any(|var| {
        get_env(var)
            .is_some_and(|v| !v.trim().is_empty())
    })
}

fn normalize_v1_base_url(raw_base_url: &str) -> String {
    let stripped = raw_base_url.trim().trim_end_matches('/');
    if stripped.ends_with("/v1") {
        format!("{stripped}/")
    } else {
        format!("{stripped}/v1/")
    }
}

fn non_empty_env(get_env: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    get_env(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub(crate) fn discover_auto_config_overlays_with(
    workdir: &Path,
    home: Option<&Path>,
    xdg_config_home: Option<&Path>,
    explicit_config_env: Option<&str>,
    disable_config: bool,
) -> Vec<PathBuf> {
    if disable_config {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let xdg_base = xdg_config_home
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| home.map(|h| h.join(".config")));
    if let Some(base) = xdg_base {
        let p = base.join("qioqio-harness").join("config.toml");
        if p.is_file() {
            candidates.push(p);
        }
    }
    if let Some(h) = home {
        let p = h.join(".qioqio").join("config.toml");
        if p.is_file() {
            candidates.push(p);
        }
    }
    let ws_cfg = workdir.join(".qioqio").join("config.toml");
    if ws_cfg.is_file() {
        candidates.push(ws_cfg);
    }
    if let Some(explicit) = explicit_config_env.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(explicit));
    }

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in candidates {
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            out.push(p);
        }
    }
    out
}

pub(crate) fn discover_auto_config_overlays(workdir: &Path) -> Vec<PathBuf> {
    if cfg!(test) {
        return Vec::new();
    }
    let disable_config = std::env::var("QIOQIO_NO_CONFIG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let explicit_cfg = std::env::var("QIOQIO_CONFIG").ok();
    discover_auto_config_overlays_with(
        workdir,
        home.as_deref(),
        xdg.as_deref(),
        explicit_cfg.as_deref(),
        disable_config,
    )
}

fn override_default_and_native_roles(profile: &mut ProfileConfig, new_model: &str) {
    let old_default = profile.model.default_model.clone();
    profile.model.default_model = new_model.to_owned();
    for binding in profile.roles.values_mut() {
        if binding.executor == ExecutorKindTag::Native
            && (binding.model.is_none() || binding.model.as_deref() == Some(old_default.as_str()))
        {
            binding.model = Some(new_model.to_owned());
        }
    }
    profile.model.fallback_models.clear();
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_env_profile_defaults_with(
    profile: &mut ProfileConfig,
    explicit_model_profile: bool,
    has_overlays: bool,
    explicit_provider: bool,
    explicit_model: bool,
    explicit_sandbox: bool,
    is_mock_or_offline: bool,
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if is_mock_or_offline {
        return Ok(());
    }

    if !explicit_sandbox && let Some(sb) = non_empty_env(&get_env, "QIOQIO_SANDBOX") {
        profile.sandbox.kind = parse_sandbox_kind_str(&sb)?;
    }

    let mut auto_detected_model: Option<String> = None;
    if !explicit_provider && let Some(prov) = non_empty_env(&get_env, "QIOQIO_PROVIDER") {
        profile.model.provider = prov;
    } else if !explicit_model_profile
        && !has_overlays
        && !explicit_provider
        && !has_provider_api_key_with(&profile.model.provider, &get_env)
    {
        if non_empty_env(&get_env, "OPENAI_API_KEY").is_some() {
            profile.model.provider = "openai".to_owned();
            auto_detected_model = Some(
                non_empty_env(&get_env, "OPENAI_MODEL")
                    .unwrap_or_else(|| "gpt-5-codex".to_owned()),
            );
        } else if non_empty_env(&get_env, "DEEPSEEK_API_KEY").is_some() {
            profile.model.provider = "deepseek".to_owned();
            auto_detected_model = Some(
                non_empty_env(&get_env, "DEEPSEEK_MODEL")
                    .unwrap_or_else(|| "deepseek-chat".to_owned()),
            );
        } else if non_empty_env(&get_env, "GEMINI_API_KEY").is_some()
            || non_empty_env(&get_env, "GOOGLE_API_KEY").is_some()
        {
            profile.model.provider = "gemini".to_owned();
            auto_detected_model = Some(
                non_empty_env(&get_env, "GEMINI_MODEL")
                    .unwrap_or_else(|| "gemini-2.5-pro".to_owned()),
            );
        } else if non_empty_env(&get_env, "OPENROUTER_API_KEY").is_some()
            || non_empty_env(&get_env, "OPEN_ROUTER_API_KEY").is_some()
        {
            profile.model.provider = "openrouter".to_owned();
            auto_detected_model = Some(
                non_empty_env(&get_env, "OPENROUTER_MODEL")
                    .unwrap_or_else(|| "anthropic/claude-sonnet-4.5".to_owned()),
            );
        } else if non_empty_env(&get_env, "GROQ_API_KEY").is_some() {
            profile.model.provider = "groq".to_owned();
            auto_detected_model = Some(
                non_empty_env(&get_env, "GROQ_MODEL")
                    .unwrap_or_else(|| "llama-3.3-70b-versatile".to_owned()),
            );
        }
    }

    if let Some(detected_model) = auto_detected_model
        && !explicit_model
    {
        override_default_and_native_roles(profile, &detected_model);
    }

    if !explicit_model {
        if let Some(qioqio_model) = non_empty_env(&get_env, "QIOQIO_MODEL") {
            override_default_and_native_roles(profile, &qioqio_model);
        } else if !has_overlays {
            let prov_lower = profile.model.provider.trim().to_ascii_lowercase();
            let provider_model_var = match prov_lower.as_str() {
                "anthropic" => Some("ANTHROPIC_MODEL"),
                "openai" | "codex" => Some("OPENAI_MODEL"),
                "deepseek" => Some("DEEPSEEK_MODEL"),
                "gemini" | "google" => Some("GEMINI_MODEL"),
                "openrouter" | "open_router" => Some("OPENROUTER_MODEL"),
                "groq" => Some("GROQ_MODEL"),
                _ => None,
            };
            if let Some(var) = provider_model_var
                && let Some(m) = non_empty_env(&get_env, var)
            {
                override_default_and_native_roles(profile, &m);
            }
            let has_custom_base = (prov_lower == "anthropic"
                && non_empty_env(&get_env, "ANTHROPIC_BASE_URL").is_some())
                || (matches!(prov_lower.as_str(), "openai" | "codex")
                    && non_empty_env(&get_env, "OPENAI_BASE_URL").is_some());
            if has_custom_base {
                profile.model.fallback_models.clear();
            }
        }
    }

    profile.validate()?;
    Ok(())
}

pub(crate) fn apply_env_profile_defaults(
    profile: &mut ProfileConfig,
    explicit_model_profile: bool,
    has_overlays: bool,
    explicit_provider: bool,
    explicit_model: bool,
    explicit_sandbox: bool,
    is_mock_or_offline: bool,
) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    apply_env_profile_defaults_with(
        profile,
        explicit_model_profile,
        has_overlays,
        explicit_provider,
        explicit_model,
        explicit_sandbox,
        is_mock_or_offline,
        |k| std::env::var(k).ok(),
    )
}

fn expand_env_template(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        if let Some((var, default_val)) = inner.split_once(":-") {
            return std::env::var(var).unwrap_or_else(|_| default_val.to_owned());
        }
        return std::env::var(inner).unwrap_or_default();
    }
    raw.to_owned()
}

pub(crate) fn resolve_blackboard_path(
    env_override: Option<PathBuf>,
    session_dir: &Path,
    backend: BlackboardBackend,
) -> PathBuf {
    if let Some(p) = env_override
        && !p.as_os_str().is_empty()
    {
        return p;
    }
    match backend {
        BlackboardBackend::SqliteWal => session_dir.join("blackboard.sqlite"),
        BlackboardBackend::JsonlGit | BlackboardBackend::InMemory => {
            session_dir.join("blackboard.jsonl")
        }
    }
}

pub(crate) fn open_blackboard_store(
    backend: BlackboardBackend,
    path: &Path,
) -> Result<Arc<dyn BlackboardStore>> {
    match backend {
        BlackboardBackend::JsonlGit => {
            let store = JsonlGitStore::open(JsonlGitConfig::new(path))?;
            Ok(Arc::new(store))
        }
        BlackboardBackend::SqliteWal => {
            let store = SqliteWalStore::open(path)?;
            Ok(Arc::new(store))
        }
        BlackboardBackend::InMemory => Ok(Arc::new(qioqio_core::InMemoryBlackboardStore::new())),
    }
}

fn parse_backend_alias(raw: &str) -> Result<BlackboardBackend> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "jsonl" | "jsonl_git" => Ok(BlackboardBackend::JsonlGit),
        "sqlite" | "sqlite_wal" => Ok(BlackboardBackend::SqliteWal),
        "in_memory" | "memory" => Ok(BlackboardBackend::InMemory),
        other => bail!(
            "unsupported blackboard backend '{other}' (expected jsonl, jsonl_git, sqlite, or sqlite_wal)"
        ),
    }
}

fn infer_backend_from_path(path: &Path) -> BlackboardBackend {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("sqlite" | "sqlite3" | "db") => BlackboardBackend::SqliteWal,
        _ => BlackboardBackend::JsonlGit,
    }
}

fn parse_bb_layer(raw: &str) -> Result<BlackboardLayer> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" => Ok(BlackboardLayer::Core),
        "working" => Ok(BlackboardLayer::Working),
        "archive" => Ok(BlackboardLayer::Archive),
        other => bail!("invalid blackboard layer '{other}' (expected core, working, or archive)"),
    }
}

fn parse_bb_kind(raw: &str) -> Result<BlackboardEntryKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fact" => Ok(BlackboardEntryKind::Fact),
        "intent" => Ok(BlackboardEntryKind::Intent),
        "hint" => Ok(BlackboardEntryKind::Hint),
        "finding" => Ok(BlackboardEntryKind::Finding),
        other => {
            bail!("invalid blackboard kind '{other}' (expected fact, intent, hint, or finding)")
        }
    }
}

fn build_genai_provider_config_with(
    profile: &ProfileConfig,
    is_offline: bool,
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<GenaiProviderConfig> {
    if is_offline {
        bail!(
            "QIOQIO_OFFLINE=1 blocks live LLM network calls; supply --mock-script <path> for deterministic offline execution"
        );
    }
    if !has_provider_api_key_with(&profile.model.provider, &get_env) {
        bail!(
            "fail-closed: no API key environment variable found for provider '{}' (set ANTHROPIC_API_KEY / OPENAI_API_KEY / DEEPSEEK_API_KEY / GEMINI_API_KEY / OPENROUTER_API_KEY, create ~/.qioqio/config.toml, or pass --mock-script <path>)",
            profile.model.provider
        );
    }

    let cache_hint = if profile.model.cache_mode != qioqio_core::CacheMode::Off {
        Some(qioqio_core::CacheHint {
            mode: profile.model.cache_mode,
            cache_key: None,
        })
    } else {
        None
    };

    let mut cfg = GenaiProviderConfig::new(profile.model.provider.clone());
    if let Some(hint) = cache_hint {
        cfg = cfg.with_default_cache_hint(hint);
    }

    let provider_lower = profile.model.provider.trim().to_ascii_lowercase();
    if matches!(provider_lower.as_str(), "openrouter" | "open_router") {
        let api_key = get_env("OPENROUTER_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| get_env("OPEN_ROUTER_API_KEY").filter(|v| !v.trim().is_empty()))
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set OPENROUTER_API_KEY)",
                    profile.model.provider
                )
            })?;
        cfg = cfg.with_endpoint(
            EndpointOverride::new()
                .with_base_url("https://openrouter.ai/api/v1/")
                .with_adapter_kind("open_router")
                .with_api_key(api_key),
        );
    } else if provider_lower == "anthropic"
        && let Some(raw_base_url) = get_env("ANTHROPIC_BASE_URL").filter(|v| !v.trim().is_empty())
    {
        let normalized_base_url = normalize_v1_base_url(&raw_base_url);
        let api_key = get_env("ANTHROPIC_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| get_env("ANTHROPIC_AUTH_TOKEN").filter(|v| !v.trim().is_empty()))
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN)",
                    profile.model.provider
                )
            })?;
        cfg = cfg.with_endpoint(
            EndpointOverride::new()
                .with_base_url(normalized_base_url)
                .with_adapter_kind("anthropic")
                .with_api_key(api_key),
        );
    } else if matches!(provider_lower.as_str(), "openai" | "codex")
        && let Some(raw_base_url) = get_env("OPENAI_BASE_URL").filter(|v| !v.trim().is_empty())
    {
        let normalized_base_url = normalize_v1_base_url(&raw_base_url);
        let api_key = get_env("OPENAI_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set OPENAI_API_KEY)",
                    profile.model.provider
                )
            })?;
        cfg = cfg.with_endpoint(
            EndpointOverride::new()
                .with_base_url(normalized_base_url)
                .with_adapter_kind("openai")
                .with_api_key(api_key),
        );
    }

    Ok(cfg)
}

fn build_live_llm_provider(profile: &ProfileConfig) -> Result<Arc<dyn LlmProvider>> {
    let cfg = build_genai_provider_config_with(profile, is_offline_env(), |var| {
        std::env::var(var).ok()
    })?;
    let primary: Arc<dyn LlmProvider> =
        Arc::new(PrefixStabilityGuard::new(Arc::new(GenaiLlmProvider::new(cfg)?)));

    if profile.model.fallback_models.is_empty() {
        return Ok(primary);
    }

    let mut targets = vec![FailoverTarget::new(Arc::clone(&primary))];
    for fb_model in &profile.model.fallback_models {
        targets.push(
            FailoverTarget::new(Arc::clone(&primary)).with_model_override(fb_model.clone()),
        );
    }
    let pool = FailoverProviderPool::new(
        format!("{}-pool", profile.model.provider),
        targets,
        FailoverConfig {
            cooldown: std::time::Duration::from_secs(profile.model.failover.cooldown_secs),
            fail_over_on_all_model_errors: false,
        },
    )?;
    Ok(Arc::new(pool))
}

pub(crate) fn build_llm_for_role(
    profile: &ProfileConfig,
    role: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> Result<Arc<dyn LlmProvider>> {
    if let Some(script) = mock_script {
        let base = script.provider_for_role(role);
        let guarded: Arc<dyn LlmProvider> = Arc::new(PrefixStabilityGuard::new(base));
        if profile.model.fallback_models.is_empty() {
            return Ok(guarded);
        }
        let mut targets = vec![FailoverTarget::new(Arc::clone(&guarded))];
        for fb in &profile.model.fallback_models {
            targets.push(FailoverTarget::new(Arc::clone(&guarded)).with_model_override(fb.clone()));
        }
        let pool = FailoverProviderPool::new(
            format!("mock-{role}-pool"),
            targets,
            FailoverConfig {
                cooldown: std::time::Duration::from_secs(profile.model.failover.cooldown_secs),
                fail_over_on_all_model_errors: false,
            },
        )?;
        return Ok(Arc::new(pool));
    }
    build_live_llm_provider(profile)
}

pub(crate) type SandboxComponents = (Option<Arc<dyn SandboxProvider>>, Option<Arc<dyn WorktreeMergeQueue>>);

fn build_local_sandbox_config(profile: &ProfileConfig) -> LocalSandboxConfig {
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
    match profile.sandbox.kind {
        SandboxKind::Local => (
            Some(Arc::new(
                LocalProcessProvider::new().with_sandbox_config(build_local_sandbox_config(profile)),
            )),
            None,
        ),
        SandboxKind::GitWorktree => {
            let wt = Arc::new(
                GitWorktreeProvider::new().with_sandbox_config(build_local_sandbox_config(profile)),
            );
            let wt_mq: Arc<dyn WorktreeMergeQueue> = Arc::clone(&wt) as Arc<dyn WorktreeMergeQueue>;
            let mq: Arc<dyn WorktreeMergeQueue> = Arc::new(AutoCommitWorktreeQueue::new(wt_mq));
            (Some(wt), Some(mq))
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
            (Some(Arc::new(docker)), None)
        }
    }
}

fn build_m09_config(profile: &ProfileConfig) -> ModelRouterConfig {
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

fn build_m08_config(profile: &ProfileConfig) -> CleanCriticConfig {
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

fn wrap_tool_deferred(registry: &mut ToolRegistry, name: &str) -> Result<()> {
    let Some(existing) = registry.get_registered(name).cloned() else {
        return Ok(());
    };
    if existing.spec.deferred {
        return Ok(());
    }
    registry.unregister(name);
    let wrapped: Arc<dyn Tool> = Arc::new(DeferredToolWrapper::new(existing.tool));
    match existing.owner_plugin {
        Some(owner) => registry.register_for_plugin(owner, wrapped)?,
        None => registry.register_builtin(wrapped)?,
    }
    Ok(())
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_plugins_and_tools(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session: Arc<dyn SessionState>,
    blackboard: Arc<dyn BlackboardStore>,
    sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    executor_registry: Arc<ExecutorRegistry>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    reviewer_llm: Option<Arc<dyn LlmProvider>>,
    secret_literals: Vec<String>,
    hitl: Arc<dyn HitlApprover>,
    teardown_on_exit: bool,
    run_stop_without_writes: bool,
    mut sandbox_plugin_override: Option<Arc<dyn HarnessPlugin>>,
) -> Result<(Arc<PluginManager>, Arc<RwLock<ToolRegistry>>)> {
    let enabled_ids = profile.plugins.effective_enabled();
    let effective_max_stop_retries = if enabled_ids
        .iter()
        .any(|id| id == "m07_deterministic_verifier")
    {
        profile
            .plugins
            .max_stop_retries
            .min(profile.plugins.config.m07_deterministic_verifier.max_stop_retries)
    } else {
        profile.plugins.max_stop_retries
    };
    let pm = Arc::new(PluginManager::with_disable_scaffolds(
        effective_max_stop_retries,
        profile.plugins.disable_scaffolds,
    ));
    let mut reg = ToolRegistry::new();

    // Register 5 core FS/PTY tools
    reg.register_builtin(Arc::new(ReadTool::new()))?;
    reg.register_builtin(Arc::new(WriteTool::new()))?;
    reg.register_builtin(Arc::new(HashlineEditTool::new()))?;
    reg.register_builtin(Arc::new(ApplyPatchTool::new()))?;
    reg.register_builtin(Arc::new(BashPtyTool::new()))?;

    let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let active_contexts: ActivePluginContexts = Arc::new(RwLock::new(BTreeMap::new()));
    reg.register_builtin(Arc::new(PolicyGuardedCodeModeTool::new(
        Arc::downgrade(&pm),
        Arc::clone(&shared_reg),
        Arc::clone(&session),
        Arc::clone(&blackboard),
        Arc::clone(&active_contexts),
        profile.scenario.default_role.clone(),
        CodeModeConfig::default(),
    )))?;

    let mut deferred_plugin_opt: Option<Arc<DeferredToolsPlugin>> = None;

    for plugin_id in &enabled_ids {
        match plugin_id.as_str() {
            "m01_exact_search" => {
                let m01 = &profile.plugins.config.m01_exact_search;
                let plugin = Arc::new(ExactSearchPlugin::new(ExactSearchConfig {
                    rg_binary: PathBuf::from(&m01.rg_binary),
                    ast_grep_binary: m01
                        .enable_ast_grep
                        .then(|| PathBuf::from(&m01.ast_grep_binary)),
                    default_max_results: m01.max_results,
                    timeout_ms: 15_000,
                    allow_outside_workdir: false,
                }));
                pm.mount(plugin, &mut reg)?;
            }
            "m02_progressive_skills" => {
                let m02 = &profile.plugins.config.m02_progressive_skills;
                let plugin = Arc::new(ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
                    skill_roots: m02.skills_dirs.iter().map(PathBuf::from).collect(),
                    agents_md_paths: m02.agents_md_paths.iter().map(PathBuf::from).collect(),
                    max_agents_md_lines: 100,
                    max_agents_md_bytes: m02.max_inline_skill_bytes,
                    max_index_skills: 64,
                }));
                pm.mount(plugin, &mut reg)?;
            }
            "m03_deferred_tools" => {
                let plugin = Arc::new(
                    DeferredToolsPlugin::new(DeferredToolsConfig::default())
                        .with_tool_registry(Arc::clone(&shared_reg)),
                );
                deferred_plugin_opt = Some(Arc::clone(&plugin));
                pm.mount(plugin, &mut reg)?;
            }
            "m04_state_blackboard" => {
                let m04 = &profile.plugins.config.m04_state_blackboard;
                let mut auto_project_layers = Vec::with_capacity(m04.auto_project_layers.len());
                for raw_layer in &m04.auto_project_layers {
                    auto_project_layers.push(parse_bb_layer(raw_layer)?);
                }
                let plugin = Arc::new(StateBlackboardPlugin::new(
                    BlackboardPluginConfig {
                        core_top_k: m04.top_k,
                        working_top_k: m04.top_k,
                        archive_top_k: m04.top_k.min(16),
                        intents_top_k: m04.top_k,
                        max_projection_chars: 12_000,
                        default_lease_secs: m04.default_lease_secs,
                        auto_project_layers,
                    },
                    Arc::clone(&blackboard),
                ));
                pm.mount(plugin, &mut reg)?;
            }
            "m05_context_hygiene" => {
                let m05 = &profile.plugins.config.m05_context_hygiene;
                let spill_path = {
                    let p = PathBuf::from(&m05.spill_dir);
                    if p.is_absolute() {
                        p
                    } else {
                        workspace_root.join(p)
                    }
                };
                let mut cfg = ContextHygieneConfig {
                    l1_spill_threshold_bytes: m05.spill_threshold_bytes,
                    spill_dir: Some(spill_path),
                    ..ContextHygieneConfig::default()
                };
                if !m05.pin_safety_rules {
                    cfg.policy_constraint_patterns.clear();
                }
                pm.mount(Arc::new(ContextHygienePlugin::new(cfg)), &mut reg)?;
            }
            "m06_sandbox_isolation" => {
                if let Some(plugin) = sandbox_plugin_override.take() {
                    pm.mount(plugin, &mut reg)?;
                } else {
                    let cfg =
                        build_m06_sandbox_config(profile, workspace_root, teardown_on_exit);
                    pm.mount(
                        Arc::new(SandboxIsolationPlugin::new(
                            cfg,
                            sandbox_provider.clone(),
                            merge_queue.clone(),
                        )),
                        &mut reg,
                    )?;
                }
            }
            "m07_deterministic_verifier" => {
                let m07 = &profile.plugins.config.m07_deterministic_verifier;
                let post_tool_commands = m07
                    .post_tool_commands
                    .iter()
                    .enumerate()
                    .map(|(i, cmd)| {
                        let mut vc = VerifierCommand::new(
                            format!("post_tool_{i}"),
                            "sh",
                            vec!["-c".to_owned(), cmd.clone()],
                        );
                        vc.env
                            .insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
                        vc
                    })
                    .collect();
                let stop_checklist = build_m07_stop_checklist(m07);
                let cfg = DeterministicVerifierConfig {
                    post_tool_commands,
                    stop_checklist,
                    post_tool_fail_hard: true,
                    require_all_stop_checks_pass: true,
                    run_stop_without_writes,
                    ..DeterministicVerifierConfig::default()
                };
                pm.mount(Arc::new(DeterministicVerifierPlugin::new(cfg)), &mut reg)?;
            }
            "m08_clean_critic" => {
                let cfg = build_m08_config(profile);
                let panel = match &reviewer_llm {
                    Some(provider) => vec![CriticPanelMember {
                        critic_id: "clean-critic-reviewer".to_owned(),
                        model: profile
                            .roles
                            .get("reviewer")
                            .and_then(|r| r.model.clone())
                            .unwrap_or_else(|| profile.model.default_model.clone()),
                        provider: Arc::clone(provider),
                        reasoning_effort: Some(qioqio_core::ReasoningEffort::High),
                    }],
                    None => Vec::new(),
                };
                let verify_citations = cfg.verify_citations_on_stop;
                let strict_citations = cfg.strict_line_symbol_match;
                let inner = CleanCriticPlugin::new(cfg, panel);
                let wrapper: Arc<dyn HarnessPlugin> = Arc::new(ConditionalCleanCriticPlugin::new(
                    inner,
                    mock_script.cloned(),
                    verify_citations,
                    strict_citations,
                ));
                pm.mount(wrapper, &mut reg)?;
            }
            "m09_model_router" => {
                let cfg = build_m09_config(profile);
                pm.mount(Arc::new(ModelRouterPlugin::new(cfg)), &mut reg)?;
            }
            "m10_safety_guard" => {
                let m10 = &profile.plugins.config.m10_safety_guard;
                let allowed_paths: Vec<PathBuf> = profile
                    .safety
                    .allowed_paths
                    .iter()
                    .map(|p| {
                        if p == "." {
                            workspace_root.to_path_buf()
                        } else {
                            PathBuf::from(p)
                        }
                    })
                    .collect();
                let writable_paths: Option<Vec<PathBuf>> = Some(
                    profile
                        .sandbox
                        .writable_paths
                        .iter()
                        .map(PathBuf::from)
                        .collect(),
                );
                let mut sensitive_globs = default_sensitive_file_globs();
                for d in &profile.safety.denied_paths {
                    if !sensitive_globs.contains(d) {
                        sensitive_globs.push(d.clone());
                    }
                }
                for d in &profile.sandbox.denied_paths {
                    if !sensitive_globs.contains(d) {
                        sensitive_globs.push(d.clone());
                    }
                }
                let mut denied_command_patterns = Vec::new();
                for pat in &profile.safety.denied_commands {
                    if !pat.trim().is_empty() {
                        denied_command_patterns.push(regex_escape_pattern(pat));
                    }
                }
                let high_risk = SafetyGuardConfig::default().high_risk_command_patterns;
                let mut require_approval_tools = BTreeSet::new();
                let mut hitl_command_patterns = Vec::new();
                let mut require_approval_on_patch_delete = false;
                for action in &profile.safety.hitl_required_actions {
                    match action.trim() {
                        "" => {}
                        "file_write" => {
                            require_approval_tools.insert("write".to_owned());
                            require_approval_tools.insert("hashline_edit".to_owned());
                            require_approval_tools.insert("apply_patch".to_owned());
                        }
                        "shell_exec" => {
                            require_approval_tools.insert("bash_pty".to_owned());
                        }
                        "destructive_write" => {
                            require_approval_on_patch_delete = true;
                            hitl_command_patterns
                                .push(r"(?i)\b(rm|rmdir|shred|truncate)\b".to_owned());
                            hitl_command_patterns
                                .push(r"(?i)\bgit\s+(clean|reset\s+--hard)\b".to_owned());
                            hitl_command_patterns.push(r"(?i)\b(mkfs|dd\s+if=)\b".to_owned());
                        }
                        "network_scan" => {
                            hitl_command_patterns.push(
                                r"(?i)\b(nmap|masscan|zmap|nikto|sqlmap|gobuster|ffuf|hydra|nc|ncat)\b"
                                    .to_owned(),
                            );
                        }
                        "exploit_exec" => {
                            hitl_command_patterns
                                .push(r"(?i)\b(msfconsole|msfvenom|exploit|poc_exec)\b".to_owned());
                        }
                        "credential_use" => {
                            hitl_command_patterns.push(
                                r"(?i)\b(ssh|scp|rsync|curl\s+.*(-u|--user|Authorization)|aws|gcloud)\b"
                                    .to_owned(),
                            );
                        }
                        other => {
                            require_approval_tools.insert(other.to_owned());
                        }
                    }
                }
                let allowed_env_keys: BTreeSet<String> =
                    profile.safety.env_allowlist.iter().cloned().collect();

                let cfg = SafetyGuardConfig {
                    allowed_paths,
                    writable_paths,
                    allow_work_dir: true,
                    sensitive_file_globs: sensitive_globs,
                    allowed_env_keys,
                    extra_secret_literals: if m10.redact_secrets_in_output {
                        collect_workspace_env_secrets(workspace_root)
                    } else {
                        Vec::new()
                    },
                    capture_process_env: m10.redact_secrets_in_output,
                    max_tool_calls: None,
                    max_steps_override: Some(profile.safety.budget.max_steps),
                    max_tokens_override: Some(profile.safety.budget.max_tokens),
                    require_approval_tools,
                    high_risk_command_patterns: high_risk,
                    require_hitl_for_high_risk: m10.require_hitl_for_high_risk,
                    enable_ask_user: m10.enable_ask_user,
                    hitl_command_patterns,
                    require_approval_on_patch_delete,
                    denied_command_patterns,
                    pin_safety_constraints: true,
                };
                let approver = Arc::clone(&hitl);
                pm.mount(Arc::new(SafetyGuardPlugin::try_new(cfg, Some(approver))?), &mut reg)?;
            }
            "m11_multi_agent_orchestrator" => {
                let m11 = &profile.plugins.config.m11_multi_agent_orchestrator;
                let cfg = MultiAgentOrchestratorConfig {
                    default_model: profile.model.default_model.clone(),
                    default_static_prefix: profile
                        .model
                        .static_system_prefix
                        .clone()
                        .unwrap_or_else(|| DEFAULT_STATIC_PREFIX.to_owned()),
                    default_budget: profile.safety.budget.to_budget_limits(),
                    multi_agent_projection: true,
                    projection_top_k: 12,
                    default_lease_secs: profile.plugins.config.m04_state_blackboard.default_lease_secs,
                };
                let _ = m11;
                pm.mount(
                    Arc::new(MultiAgentOrchestratorPlugin::new(
                        cfg,
                        Arc::clone(&executor_registry),
                        Some(Arc::clone(&blackboard)),
                    )),
                    &mut reg,
                )?;
            }
            "m12_temporary_scaffolds" => {
                let m12 = &profile.plugins.config.m12_temporary_scaffolds;
                let cfg = TemporaryScaffoldsConfig {
                    enable_loop_detection: m12.loop_detection_enabled,
                    loop_window_size: m12.loop_window.max(2),
                    enable_reflector: m12.reflector_enabled,
                    enable_pre_completion_checklist: m12.pre_completion_checklist_enabled,
                    ..TemporaryScaffoldsConfig::default()
                };
                let wrapper: Arc<dyn HarnessPlugin> = Arc::new(ScriptAwareScaffoldsPlugin::new(
                    TemporaryScaffoldsPlugin::new(cfg),
                    mock_script.is_some(),
                ));
                pm.mount(wrapper, &mut reg)?;
            }
            _ => {}
        }
    }

    // Replace audited_rg with AuditedRgBridgeTool (enforces denied_paths + "matches"/"content" alias)
    if reg.contains("audited_rg") {
        let owner = reg
            .get_registered("audited_rg")
            .and_then(|r| r.owner_plugin.clone());
        reg.unregister("audited_rg");
        let bridge: Arc<dyn Tool> = Arc::new(AuditedRgBridgeTool::new(profile));
        match owner {
            Some(plugin_id) => reg.register_for_plugin(plugin_id, bridge)?,
            None => reg.register_builtin(bridge)?,
        }
    } else {
        reg.register_builtin(Arc::new(AuditedRgBridgeTool::new(profile)))?;
    }
    if !reg.contains("ast_grep_wrapper") {
        reg.register_builtin(Arc::new(AstGrepWrapperTool::new()))?;
    }
    if !reg.contains("tool_search") {
        let mask = Arc::new(DeferredToolMask::new());
        reg.register_builtin(Arc::new(ToolSearchTool::new(Arc::clone(&shared_reg), mask)))?;
    }
    if let Some(existing_search) = reg.get_registered("tool_search").cloned() {
        reg.unregister("tool_search");
        let bridged: Arc<dyn Tool> =
            Arc::new(ToolSearchBridgeTool::new(existing_search.tool, Arc::clone(&shared_reg)));
        match existing_search.owner_plugin {
            Some(plugin_id) => reg.register_for_plugin(plugin_id, bridged)?,
            None => reg.register_builtin(bridged)?,
        }
    }

    // Mark ast_grep_wrapper as deferred when M03 defer_by_default is enabled
    // (core apply_patch remains non-deferred and directly visible).
    if enabled_ids.iter().any(|id| id == "m03_deferred_tools")
        && profile.plugins.config.m03_deferred_tools.defer_by_default
    {
        wrap_tool_deferred(&mut reg, "ast_grep_wrapper")?;
    }

    // Mount RuntimePolicyPlugin LAST so it runs after M03::before_model and enforces masks/params
    pm.mount(
        Arc::new(RuntimePolicyPlugin::with_context_tracking(
            profile.clone(),
            active_contexts,
            secret_literals,
        )),
        &mut reg,
    )?;

    // Synchronize shared_reg so ToolSearchTool & PolicyGuardedCodeModeTool see the exact final ToolRegistry
    {
        let mut shared_guard = shared_reg
            .write()
            .map_err(|_| anyhow!("shared tool registry lock poisoned"))?;
        *shared_guard = reg.clone();
    }

    if let Some(m03) = deferred_plugin_opt {
        let specs = reg.all_specs();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let m03_clone = Arc::clone(&m03);
            tokio::task::block_in_place(|| {
                handle.block_on(async move {
                    m03_clone.seed_catalog(specs).await;
                });
            });
        }
    }

    Ok((pm, shared_reg))
}

fn build_m07_stop_checklist(m07: &M07DeterministicVerifierConfig) -> Vec<VerifierCommand> {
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

fn regex_escape_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for ch in raw.chars() {
        if "\\.+*?()|[]{}^$".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[derive(Default)]
struct AcpNetworkTargets {
    cidrs: Vec<IpNet>,
    domains: Vec<String>,
}

fn acp_is_env_dump(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("/proc/self/environ") || lower.contains("export -p") {
        return true;
    }
    lower
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '`'))
        .any(|tok| {
            matches!(
                tok.trim_matches(['"', '\'']),
                "env" | "printenv" | "/usr/bin/env" | "/bin/env" | "/usr/bin/printenv" | "/bin/printenv"
            )
        })
}

fn acp_collect_structured_paths(val: &Value) -> Vec<String> {
    fn walk(v: &Value, key_hint: &str, depth: usize, out: &mut Vec<String>) {
        if depth > 32 {
            out.push("..".to_owned());
            return;
        }
        match v {
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    return;
                }
                let is_path_key = matches!(
                    key_hint,
                    "path" | "filepath" | "cwd" | "dir" | "directory" | "target" | "targetpath"
                        | "targetfile" | "oldpath" | "newpath" | "location" | "locations"
                        | "uri" | "fileuri"
                );
                if is_path_key
                    || t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                    || t.starts_with('/')
                    || t.starts_with("../")
                    || t.starts_with("~/")
                {
                    out.push(t.to_owned());
                } else if matches!(
                    key_hint,
                    "command"
                        | "cmd"
                        | "code"
                        | "script"
                        | "exec"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "args"
                        | "arguments"
                        | "argv"
                ) {
                    for tok in t.split(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | '(' | '$')) {
                        let c = tok.trim_matches('`');
                        if c.is_empty() {
                            continue;
                        }
                        if c.starts_with('/')
                            || c.starts_with("~/")
                            || c.contains("../")
                            || c == ".env"
                            || c.starts_with(".env.")
                            || c.ends_with(".pem")
                            || c.ends_with(".key")
                            || c.starts_with("id_rsa")
                            || c.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
                        {
                            out.push(c.to_owned());
                        }
                    }
                }
            }
            Value::Array(arr) => arr.iter().for_each(|i| walk(i, key_hint, depth + 1, out)),
            Value::Object(map) => {
                for (k, child) in map {
                    let norm: String = k.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
                    walk(child, &norm, depth + 1, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(val, "", 0, &mut out);
    out
}

fn parse_ipv4_shorthand(raw: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        return Some(ip);
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let a = parts[0].parse::<u8>().ok()?;
    let ip = match parts.len() {
        2 => {
            let tail = parts[1].parse::<u32>().ok()?;
            if tail > 0x00ff_ffff { return None; }
            std::net::Ipv4Addr::new(a, ((tail >> 16) & 0xff) as u8, ((tail >> 8) & 0xff) as u8, (tail & 0xff) as u8)
        }
        3 => {
            let b = parts[1].parse::<u8>().ok()?;
            let tail = parts[2].parse::<u16>().ok()?;
            std::net::Ipv4Addr::new(a, b, (tail >> 8) as u8, (tail & 0xff) as u8)
        }
        _ => return None,
    };
    Some(std::net::IpAddr::V4(ip))
}

fn acp_extract_network_targets(val: &Value) -> std::result::Result<AcpNetworkTargets, String> {
    let mut strings = Vec::new();
    AcpPolicyGuard::collect_json_strings(val, &mut strings);
    let mut out = AcpNetworkTargets::default();
    for raw in strings {
        for tok in raw.split_whitespace() {
            let clean = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
            if let Some((_, rest)) = clean.split_once("://") {
                if clean.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
                    continue;
                }
                let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
                let host_only = host_port.rsplit_once('@').map_or(host_port, |(_, h)| h);
                let host = if let Some(b) = host_only.strip_prefix('[') {
                    b.split(']').next().unwrap_or("")
                } else {
                    host_only.split(':').next().unwrap_or("")
                };
                if let Some(ip) = parse_ipv4_shorthand(host) {
                    out.cidrs.push(IpNet::from(ip));
                } else if !host.is_empty() {
                    out.domains.push(host.to_ascii_lowercase());
                }
            } else if let Ok(net) = clean.parse::<IpNet>() {
                out.cidrs.push(net);
            } else if let Some(ip) = parse_ipv4_shorthand(clean) {
                out.cidrs.push(IpNet::from(ip));
            }
        }
    }
    Ok(out)
}

#[derive(Clone)]
struct AcpPolicyGuard {
    effective_root: PathBuf,
    allowed_roots: Vec<PathBuf>,
    resolved_writable: Vec<PathBuf>,
    covers_ws: bool,
    sensitive_globset: GlobSet,
    high_risk_regexes: Vec<Regex>,
    denied_command_regexes: Vec<Regex>,
    enforce_network_scope: bool,
    allowed_cidrs: Vec<IpNet>,
    allowed_domains: Vec<String>,
}

impl AcpPolicyGuard {
    fn from_profile(profile: &ProfileConfig, workspace_root: &Path) -> Result<Self> {
        Self::for_execution(profile, workspace_root, workspace_root, None)
    }

    fn for_execution(
        profile: &ProfileConfig,
        workspace_root: &Path,
        work_dir: &Path,
        sandbox_handle: Option<&SandboxHandle>,
    ) -> Result<Self> {
        let canon_ws = canonicalize_with_nonexistent_tail(workspace_root)
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let canon_wd = if !work_dir.as_os_str().is_empty() && work_dir.exists() {
            canonicalize_with_nonexistent_tail(work_dir).unwrap_or_else(|_| canon_ws.clone())
        } else {
            canon_ws.clone()
        };
        let is_worktree = sandbox_handle.is_some_and(|h| h.kind == SandboxKind::GitWorktree)
            || (profile.sandbox.kind == SandboxKind::GitWorktree && canon_wd != canon_ws);
        let effective_root = if is_worktree || !canon_wd.starts_with(&canon_ws) {
            canon_wd.clone()
        } else {
            canon_ws.clone()
        };
        let repo_root = sandbox_handle
            .and_then(|h| canonicalize_with_nonexistent_tail(&h.workspace_root).ok());

        let mut allowed_roots = vec![effective_root.clone()];
        for raw in &profile.safety.allowed_paths {
            if raw == "." {
                continue;
            }
            let p = Path::new(raw);
            if is_worktree {
                if p.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(p, &canon_ws);
                    if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                        let remapped = if rel.as_os_str().is_empty() {
                            canon_wd.clone()
                        } else {
                            canon_wd.join(rel)
                        };
                        allowed_roots.push(remapped);
                    } else if let Some(rr) = repo_root.as_ref()
                        && let Ok(rel) = norm_abs.strip_prefix(rr)
                    {
                        let remapped = if rel.as_os_str().is_empty() {
                            canon_wd.clone()
                        } else {
                            canon_wd.join(rel)
                        };
                        allowed_roots.push(remapped);
                    } else {
                        allowed_roots.push(norm_abs);
                    }
                } else {
                    allowed_roots.push(policy_normalize_rule_path(p, &canon_wd));
                }
            } else {
                let joined = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    canon_ws.join(p)
                };
                if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
                    allowed_roots.push(canon);
                }
            }
        }

        let mut resolved_writable = Vec::new();
        let mut covers_ws = false;
        for raw_wp in &profile.sandbox.writable_paths {
            if raw_wp == "." {
                covers_ws = true;
                if is_worktree {
                    resolved_writable.push(canon_wd.clone());
                } else {
                    resolved_writable.push(canon_ws.clone());
                    if canon_wd != canon_ws {
                        resolved_writable.push(canon_wd.clone());
                    }
                }
            } else {
                let wp_path = Path::new(raw_wp);
                if wp_path.is_absolute() {
                    let norm_abs = policy_normalize_rule_path(wp_path, &canon_ws);
                    if is_worktree {
                        if let Ok(rel) = norm_abs.strip_prefix(&canon_ws) {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(remapped);
                        } else if let Some(rr) = repo_root.as_ref()
                            && let Ok(rel) = norm_abs.strip_prefix(rr)
                        {
                            let remapped = if rel.as_os_str().is_empty() {
                                canon_wd.clone()
                            } else {
                                canon_wd.join(rel)
                            };
                            if remapped == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(remapped);
                        } else {
                            if norm_abs == canon_wd {
                                covers_ws = true;
                            }
                            resolved_writable.push(norm_abs);
                        }
                    } else {
                        if norm_abs == canon_ws || norm_abs == canon_wd {
                            covers_ws = true;
                        }
                        resolved_writable.push(norm_abs);
                    }
                } else if is_worktree {
                    let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                    if norm_wd_wp == canon_wd {
                        covers_ws = true;
                    }
                    resolved_writable.push(norm_wd_wp);
                } else {
                    let norm_ws_wp = policy_normalize_rule_path(wp_path, &canon_ws);
                    if norm_ws_wp == canon_ws {
                        covers_ws = true;
                    }
                    resolved_writable.push(norm_ws_wp);
                    if canon_wd != canon_ws {
                        let norm_wd_wp = policy_normalize_rule_path(wp_path, &canon_wd);
                        if norm_wd_wp == canon_wd {
                            covers_ws = true;
                        }
                        resolved_writable.push(norm_wd_wp);
                    }
                }
            }
        }

        let mut sensitive_globs = default_sensitive_file_globs();
        for d in profile
            .safety
            .denied_paths
            .iter()
            .chain(profile.sandbox.denied_paths.iter())
        {
            if !sensitive_globs.contains(d) {
                sensitive_globs.push(d.clone());
            }
        }
        let mut glob_builder = GlobSetBuilder::new();
        for raw in &sensitive_globs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("~/") {
                let expanded = format!("**/{rest}");
                glob_builder.add(
                    Glob::new(&expanded)
                        .with_context(|| format!("invalid sensitive glob '{trimmed}'"))?,
                );
            }
            glob_builder.add(
                Glob::new(trimmed).with_context(|| format!("invalid sensitive glob '{trimmed}'"))?,
            );
        }
        let sensitive_globset = glob_builder
            .build()
            .context("failed to build ACP sensitive globset")?;

        let mut high_risk_regexes = Vec::new();
        for pat in &SafetyGuardConfig::default().high_risk_command_patterns {
            high_risk_regexes.push(
                Regex::new(pat)
                    .with_context(|| format!("invalid high-risk command regex '{pat}'"))?,
            );
        }

        let mut denied_command_regexes = Vec::new();
        for pat in &profile.safety.denied_commands {
            if !pat.trim().is_empty() {
                let escaped = regex_escape_pattern(pat);
                denied_command_regexes.push(
                    Regex::new(&escaped)
                        .with_context(|| format!("invalid denied command pattern '{pat}'"))?,
                );
            }
        }

        let mut allowed_cidrs = Vec::new();
        for raw in &profile.safety.allowed_cidrs {
            let net: IpNet = raw
                .parse()
                .with_context(|| format!("invalid safety.allowed_cidrs entry '{raw}'"))?;
            allowed_cidrs.push(net);
        }

        let enforce_network_scope =
            profile.safety.fail_closed || profile.safety.network_mode != NetworkPolicy::Unrestricted;

        Ok(Self {
            effective_root,
            allowed_roots,
            resolved_writable,
            covers_ws,
            sensitive_globset,
            high_risk_regexes,
            denied_command_regexes,
            enforce_network_scope,
            allowed_cidrs,
            allowed_domains: profile.safety.allowed_domains.clone(),
        })
    }

    fn collect_json_strings(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::String(s) => out.push(s.clone()),
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_json_strings(item, out);
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    Self::collect_json_strings(v, out);
                }
            }
            _ => {}
        }
    }

    fn contains_docker_sock(view: &AcpPermissionRequest) -> bool {
        if view
            .tool_name
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("docker.sock"))
            || view.title.to_ascii_lowercase().contains("docker.sock")
            || view
                .locations
                .iter()
                .any(|p| p.to_string_lossy().to_ascii_lowercase().contains("docker.sock"))
        {
            return true;
        }
        if let Some(raw) = &view.raw_input {
            let mut strings = Vec::new();
            Self::collect_json_strings(raw, &mut strings);
            if strings
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("docker.sock"))
            {
                return true;
            }
        }
        false
    }

    fn normalize_bb_name(raw: &str) -> &str {
        let lower = raw.trim();
        let stripped = if let Some(rest) = lower.strip_prefix("mcp__") {
            rest.split_once("__").map_or(rest, |(_, tail)| tail)
        } else if let Some((_, tail)) = lower.rsplit_once('/') {
            tail
        } else if let Some((_, tail)) = lower.rsplit_once('.') {
            tail
        } else {
            lower
        };
        stripped.strip_prefix("mcp_").unwrap_or(stripped)
    }

    fn has_shell_metacharacters(s: &str) -> bool {
        s.contains("&&")
            || s.contains("||")
            || s.contains("$(")
            || s.contains("${")
            || s.contains("<(")
            || s.contains(">(")
            || s.chars()
                .any(|c| matches!(c, ';' | '|' | '&' | '`' | '>' | '<' | '\n' | '\r'))
    }

    fn normalize_json_key(k: &str) -> String {
        k.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }

    fn is_acp_command_key(norm: &str) -> bool {
        matches!(
            norm,
            "command"
                | "cmd"
                | "shell"
                | "script"
                | "code"
                | "exec"
                | "argv"
                | "commandline"
                | "shellcommand"
                | "runcommand"
                | "program"
                | "executable"
                | "bin"
                | "args"
                | "arguments"
                | "cli"
        )
    }

    fn is_acp_expanded_path_key(norm: &str) -> bool {
        matches!(
            norm,
            "path"
                | "paths"
                | "file"
                | "files"
                | "filepath"
                | "filepaths"
                | "target"
                | "targets"
                | "targetpath"
                | "targetpaths"
                | "oldpath"
                | "newpath"
                | "dir"
                | "dirpath"
                | "directory"
                | "root"
                | "rootpath"
                | "cwd"
                | "cwdpath"
                | "workdir"
                | "workingdir"
                | "workingdirectory"
                | "from"
                | "to"
                | "source"
                | "sources"
                | "sourcepath"
                | "src"
                | "srcpath"
                | "destination"
                | "destinations"
                | "dest"
                | "dst"
                | "dstpath"
                | "filename"
                | "output"
                | "outputpath"
                | "inputpath"
                | "location"
                | "locations"
                | "base"
                | "basedir"
                | "basepath"
                | "symlink"
                | "link"
                | "linktarget"
                | "targetfile"
                | "targetfiles"
                | "sourcefile"
                | "sourcefiles"
                | "srcfile"
                | "srcfiles"
                | "destfile"
                | "destfiles"
                | "destinationfile"
                | "destinationfiles"
                | "dstfile"
                | "dstfiles"
                | "relpath"
                | "relpaths"
                | "relativepath"
                | "relativepaths"
                | "fspath"
                | "fspaths"
                | "localpath"
                | "fileuri"
                | "fileuris"
                | "filepathuri"
                | "filepathuris"
                | "pathuri"
                | "symlinktarget"
                | "inputfile"
                | "outputfile"
                | "oldfile"
                | "newfile"
                | "editfile"
                | "patchfile"
                | "configfile"
                | "docuri"
                | "resourceuri"
                | "uri"
                | "uris"
        )
    }

    fn is_acp_prose_or_meta_key(norm: &str) -> bool {
        matches!(
            norm,
            "content"
                | "newcontent"
                | "oldcontent"
                | "body"
                | "text"
                | "value"
                | "note"
                | "message"
                | "msg"
                | "description"
                | "prompt"
                | "question"
                | "answer"
                | "pattern"
                | "regex"
                | "query"
                | "title"
                | "reason"
                | "summary"
                | "key"
                | "layer"
                | "kind"
                | "author"
                | "owner"
                | "prefix"
                | "starthash"
                | "endhash"
                | "operation"
                | "language"
                | "mode"
                | "id"
                | "toolcallid"
                | "sessionid"
                | "name"
                | "toolname"
                | "type"
                | "status"
        )
    }

    fn is_file_uri_str(s: &str) -> bool {
        let t = s.trim();
        t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    }

    fn has_non_file_uri_scheme(s: &str) -> bool {
        let Some((scheme, _)) = s.trim().split_once("://") else {
            return false;
        };
        !scheme.eq_ignore_ascii_case("file")
    }

    fn extract_embedded_file_uris(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut search_from = 0usize;
        while search_from < s.len() {
            let slice = &s[search_from..];
            let mut found = None;
            for (rel_idx, _) in slice.char_indices() {
                let tail = &slice[rel_idx..];
                let abs_idx = search_from + rel_idx;
                let prev_is_alnum = abs_idx > 0
                    && s[..abs_idx]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphanumeric());
                if tail.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://"))
                    || (!prev_is_alnum
                        && tail.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")))
                {
                    found = Some(abs_idx);
                    break;
                }
            }
            let Some(start) = found else {
                break;
            };
            let rest = &s[start..];
            let end_rel = rest
                .char_indices()
                .find(|&(_, ch)| {
                    ch.is_whitespace()
                        || matches!(
                            ch,
                            '"' | '\'' | '`' | '<' | '>' | ';' | '|' | '&' | ')' | ']' | '}' | ','
                        )
                })
                .map_or(rest.len(), |(idx, _)| idx);
            let uri = &rest[..end_rel];
            if !uri.is_empty() {
                out.push(uri.to_owned());
            }
            search_from = start + 5;
        }
        out
    }

    fn push_filtered_paths(extracted: Vec<String>, out: &mut Vec<String>) {
        for p in extracted {
            if !Self::has_non_file_uri_scheme(&p) {
                out.push(p);
            } else {
                out.extend(Self::extract_embedded_file_uris(&p));
            }
        }
    }

    fn relative_path_hits_symlink(base: &Path, raw: &str) -> bool {
        if raw.is_empty() || raw.contains('\0') || raw.contains("://") {
            return false;
        }
        let normalized = raw.replace('\\', "/");
        let p = Path::new(&normalized);
        if p.is_absolute() {
            return false;
        }
        let mut cur = base.to_path_buf();
        for comp in p.components() {
            match comp {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => return true,
                std::path::Component::Normal(seg) => {
                    cur.push(seg);
                    match std::fs::symlink_metadata(&cur) {
                        Ok(meta) if meta.file_type().is_symlink() => return true,
                        Ok(_) => {}
                        Err(_) => return false,
                    }
                }
                _ => return false,
            }
        }
        false
    }

    fn collect_scalar_or_array_strings(val: &Value, out: &mut Vec<String>) {
        match val {
            Value::String(s) => out.push(s.clone()),
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_scalar_or_array_strings(item, out);
                }
            }
            _ => {}
        }
    }

    fn raw_input_has_command_key(val: &Value) -> bool {
        fn walk(v: &Value, depth: usize) -> bool {
            if depth > 32 {
                return true;
            }
            match v {
                Value::Array(arr) => arr.iter().any(|item| walk(item, depth + 1)),
                Value::Object(map) => map.iter().any(|(k, child)| {
                    let norm = AcpPolicyGuard::normalize_json_key(k);
                    AcpPolicyGuard::is_acp_command_key(&norm) || walk(child, depth + 1)
                }),
                _ => false,
            }
        }
        walk(val, 0)
    }

    fn raw_input_has_command_payload(raw: Option<&Value>) -> bool {
        match raw {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => !s.trim().is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            Some(Value::Bool(_) | Value::Number(_)) => true,
            Some(v @ Value::Object(_)) => Self::raw_input_has_command_key(v),
        }
    }

    fn collect_command_strings(val: &Value, depth: usize, out: &mut Vec<String>) {
        if depth > 32 {
            return;
        }
        match val {
            Value::String(s) if depth == 0 => out.push(s.clone()),
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_command_strings(item, depth + 1, out);
                }
            }
            Value::Object(map) => {
                let mut prog_parts = Vec::new();
                let mut cmd_parts = Vec::new();
                let mut arg_parts = Vec::new();
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    if matches!(norm.as_str(), "program" | "executable" | "bin") {
                        Self::collect_scalar_or_array_strings(v, &mut prog_parts);
                    } else if matches!(
                        norm.as_str(),
                        "command"
                            | "cmd"
                            | "shell"
                            | "cli"
                            | "commandline"
                            | "shellcommand"
                            | "runcommand"
                            | "exec"
                    ) {
                        let mut entry = Vec::new();
                        Self::collect_scalar_or_array_strings(v, &mut entry);
                        if !entry.is_empty() {
                            cmd_parts.push(entry.join(" "));
                        }
                    } else if matches!(norm.as_str(), "args" | "arguments" | "argv") {
                        Self::collect_scalar_or_array_strings(v, &mut arg_parts);
                    }
                    if Self::is_acp_command_key(&norm) {
                        if v.is_object() {
                            Self::collect_command_strings(v, depth + 1, out);
                            if !matches!(norm.as_str(), "args" | "arguments" | "argv") {
                                Self::collect_json_strings(v, out);
                            }
                        } else {
                            if v.is_array() {
                                Self::collect_command_strings(v, depth + 1, out);
                            }
                            let mut key_strs = Vec::new();
                            Self::collect_json_strings(v, &mut key_strs);
                            if key_strs.len() > 1 {
                                out.push(key_strs.join(" "));
                            }
                            out.extend(key_strs);
                        }
                    } else {
                        Self::collect_command_strings(v, depth + 1, out);
                    }
                }
                if !arg_parts.is_empty() {
                    let joined_args = arg_parts.join(" ");
                    if prog_parts.len() > 1 {
                        out.push(format!("{} {joined_args}", prog_parts.join(" ")));
                    }
                    for prog in &prog_parts {
                        out.push(format!("{prog} {joined_args}"));
                    }
                    for cmd in &cmd_parts {
                        out.push(format!("{cmd} {joined_args}"));
                    }
                }
            }
            _ => {}
        }
    }

    fn bb_tool_identity(view: &AcpPermissionRequest) -> Option<bool> {
        let cand_lower = if let Some(name) = &view.tool_name {
            name.to_ascii_lowercase()
        } else {
            view.title
                .split_whitespace()
                .next()?
                .to_ascii_lowercase()
        };
        let norm = Self::normalize_bb_name(&cand_lower);
        match norm {
            "bb_read" | "bb_list" => Some(true),
            "bb_write" | "bb_claim" | "bb_claim_intent" | "bb_release" | "bb_release_intent" => {
                Some(false)
            }
            _ => None,
        }
    }

    fn has_deep_forbidden_bb_key(val: &Value, depth: usize) -> Option<String> {
        if depth > 32 {
            return Some("rawInput nesting depth exceeded".to_owned());
        }
        match val {
            Value::Array(arr) => {
                for item in arr {
                    if let Some(reason) = Self::has_deep_forbidden_bb_key(item, depth + 1) {
                        return Some(reason);
                    }
                }
                None
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    if matches!(
                        norm.as_str(),
                        "command"
                            | "cmd"
                            | "shell"
                            | "exec"
                            | "script"
                            | "patch"
                            | "diff"
                            | "argv"
                            | "stdin"
                            | "commandline"
                            | "shellcommand"
                            | "runcommand"
                            | "program"
                            | "executable"
                            | "bin"
                            | "args"
                            | "arguments"
                            | "cli"
                    ) {
                        return Some(format!("forbidden nested key '{k}' in blackboard request"));
                    }
                    if let Some(reason) = Self::has_deep_forbidden_bb_key(v, depth + 1) {
                        return Some(reason);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn validate_bb_request(&self, view: &AcpPermissionRequest) -> std::result::Result<(), String> {
        if matches!(
            view.tool_kind.as_deref(),
            Some("edit" | "delete" | "move" | "execute" | "fetch" | "switch_mode")
        ) {
            return Err(format!(
                "fail-closed denied blackboard request with disallowed tool_kind '{:?}'",
                view.tool_kind
            ));
        }
        if !view.locations.is_empty() {
            return Err("fail-closed denied blackboard request with non-empty locations".to_owned());
        }
        if Self::contains_docker_sock(view) {
            return Err(format!(
                "fail-closed M10 blocked docker.sock access in '{}'",
                view.title
            ));
        }
        if Self::has_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(Self::has_shell_metacharacters)
        {
            return Err(format!(
                "fail-closed denied shell metacharacters in blackboard request '{}'",
                view.title
            ));
        }
        let header_matches_regex = |regexes: &[Regex]| {
            regexes.iter().any(|re| {
                re.is_match(&view.title)
                    || view
                        .tool_name
                        .as_deref()
                        .is_some_and(|name| re.is_match(name))
            })
        };
        if header_matches_regex(&self.high_risk_regexes) {
            return Err(format!(
                "fail-closed denied high-risk pattern in blackboard request '{}'",
                view.title
            ));
        }
        if header_matches_regex(&self.denied_command_regexes) {
            return Err(format!(
                "fail-closed M10 blocked denied command pattern in '{}'",
                view.title
            ));
        }
        if acp_is_env_dump(&view.title)
            || view.tool_name.as_deref().is_some_and(acp_is_env_dump)
        {
            return Err(format!(
                "fail-closed M10 blocked env-dump tokens in blackboard request '{}'",
                view.title
            ));
        }

        if let Some(raw) = &view.raw_input {
            let Value::Object(map) = raw else {
                if matches!(raw, Value::Null) {
                    return Ok(());
                }
                return Err(
                    "fail-closed denied non-object rawInput in blackboard request".to_owned(),
                );
            };
            for k in map.keys() {
                let norm = Self::normalize_json_key(k);
                if matches!(
                    norm.as_str(),
                    "path"
                        | "file"
                        | "filepath"
                        | "target"
                        | "targetpath"
                        | "oldpath"
                        | "newpath"
                        | "dir"
                        | "dirpath"
                        | "directory"
                        | "cwd"
                        | "cwdpath"
                        | "workdir"
                        | "workingdir"
                        | "workingdirectory"
                        | "root"
                        | "rootpath"
                        | "from"
                        | "to"
                        | "paths"
                        | "files"
                        | "filepaths"
                        | "targets"
                        | "targetpaths"
                        | "locations"
                        | "source"
                        | "sourcepath"
                        | "sources"
                        | "src"
                        | "srcpath"
                        | "destination"
                        | "destinations"
                        | "dest"
                        | "dst"
                        | "dstpath"
                        | "targetfile"
                        | "targetfiles"
                        | "sourcefile"
                        | "sourcefiles"
                        | "srcfile"
                        | "srcfiles"
                        | "destfile"
                        | "destfiles"
                        | "destinationfile"
                        | "destinationfiles"
                        | "dstfile"
                        | "dstfiles"
                        | "relpath"
                        | "relpaths"
                        | "relativepath"
                        | "relativepaths"
                        | "fspath"
                        | "localpath"
                        | "fileuri"
                        | "fileuris"
                        | "filepathuri"
                        | "pathuri"
                        | "symlinktarget"
                        | "inputfile"
                        | "outputfile"
                        | "oldfile"
                        | "newfile"
                        | "url"
                        | "urls"
                        | "uri"
                        | "uris"
                        | "patch"
                        | "diff"
                        | "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "code"
                        | "edits"
                        | "argv"
                        | "stdin"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "program"
                        | "executable"
                        | "bin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) {
                    return Err(format!(
                        "fail-closed denied smuggled top-level key '{k}' in blackboard request"
                    ));
                }
            }
            if let Some(reason) = Self::has_deep_forbidden_bb_key(raw, 0) {
                return Err(format!("fail-closed {reason}"));
            }
        }
        Ok(())
    }

    fn tokenize_alnum_lower(s: &str) -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|tok| !tok.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn contains_keyword(tokens: &[&str], kw: &str) -> bool {
        let kw_toks: Vec<&str> = kw
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        !kw_toks.is_empty()
            && kw_toks.len() <= tokens.len()
            && tokens.windows(kw_toks.len()).any(|w| w == kw_toks.as_slice())
    }

    fn classify_request(&self, view: &AcpPermissionRequest) -> (bool, bool, bool, bool, bool) {
        let bb_ro_opt = Self::bb_tool_identity(view);
        let is_bb = bb_ro_opt.is_some();
        let is_bb_read_only = bb_ro_opt.unwrap_or(false);

        let haystack = format!(
            "{} {}",
            view.tool_name.as_deref().unwrap_or(""),
            view.title
        );
        let tokens = Self::tokenize_alnum_lower(&haystack);
        let tok_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let has_ws_sh_exec = haystack
            .split_whitespace()
            .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "sh" | "/bin/sh"));

        let is_cmd = !is_bb
            && (view.tool_kind.as_deref() == Some("execute")
                || Self::raw_input_has_command_payload(view.raw_input.as_ref())
                || Self::has_shell_metacharacters(&view.title)
                || view
                    .tool_name
                    .as_deref()
                    .is_some_and(Self::has_shell_metacharacters)
                || has_ws_sh_exec
                || [
                    "exec", "bash", "shell", "command", "run", "bash_pty", "zsh", "env",
                    "printenv", "environ",
                ]
                .iter()
                .any(|kw| Self::contains_keyword(&tok_refs, kw)));
        let is_write = !is_bb
            && (matches!(
                view.tool_kind.as_deref(),
                Some("edit" | "delete" | "move")
            ) || [
                "write",
                "edit",
                "delete",
                "remove",
                "rm",
                "patch",
                "apply_patch",
                "hashline_edit",
                "create",
                "mkdir",
                "chmod",
                "chown",
                "mv",
                "cp",
            ]
            .iter()
            .any(|kw| Self::contains_keyword(&tok_refs, kw)));
        let is_read = !is_cmd
            && !is_write
            && (is_bb_read_only || (!is_bb && is_safe_permission_request(view)));

        (is_bb, is_bb_read_only, is_cmd, is_write, is_read)
    }

    fn collect_recursive_patch_paths(
        val: &Value,
        tool_is_patch: bool,
        depth: usize,
        out: &mut Vec<String>,
    ) {
        if depth > 32 {
            return;
        }
        match val {
            Value::Array(arr) => {
                for item in arr {
                    Self::collect_recursive_patch_paths(item, tool_is_patch, depth + 1, out);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    if (matches!(norm.as_str(), "patch" | "diff")
                        || (tool_is_patch && norm == "content"))
                        && let Some(patch_str) = v.as_str()
                    {
                        out.extend(extract_patch_target_paths(patch_str, 1));
                    } else {
                        Self::collect_recursive_patch_paths(v, tool_is_patch, depth + 1, out);
                    }
                }
            }
            _ => {}
        }
    }

    fn collect_acp_supplemental_paths(
        &self,
        val: &Value,
        _tool_name: &str,
        depth: usize,
        key_ctx: &str,
        out: &mut Vec<String>,
    ) {
        if depth > 32 {
            out.push("..".to_owned());
            return;
        }
        match val {
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return;
                }
                match key_ctx {
                    "uri" => {
                        let embedded = Self::extract_embedded_file_uris(trimmed);
                        if !embedded.is_empty() {
                            out.extend(embedded);
                        } else if Self::is_file_uri_str(trimmed) || !trimmed.contains("://") {
                            out.push(trimmed.to_owned());
                        }
                    }
                    "expanded_path" => {
                        out.push(trimmed.to_owned());
                        out.extend(Self::extract_embedded_file_uris(trimmed));
                    }
                    "url" => {
                        out.extend(Self::extract_embedded_file_uris(trimmed));
                        let p = Path::new(trimmed);
                        if Self::is_file_uri_str(trimmed)
                            || trimmed.contains("..")
                            || trimmed.starts_with('/')
                            || trimmed.starts_with("~/")
                            || trimmed.starts_with("./")
                            || trimmed.starts_with(".\\")
                            || self.sensitive_globset.is_match(p)
                            || self
                                .sensitive_globset
                                .is_match(p.file_name().unwrap_or_default())
                            || Self::relative_path_hits_symlink(&self.effective_root, trimmed)
                        {
                            out.push(trimmed.to_owned());
                        }
                    }
                    "command" => {
                        for tok in trimmed.split_whitespace() {
                            out.extend(Self::extract_embedded_file_uris(tok));
                            if Self::is_file_uri_str(tok)
                                || Self::relative_path_hits_symlink(&self.effective_root, tok)
                            {
                                out.push(tok.to_owned());
                                continue;
                            }
                            if let Some((lhs, rhs)) = tok.split_once('=')
                                && !lhs.contains(['/', '\\', '?', '#'])
                            {
                                let rhs_trim = rhs.trim();
                                if Self::is_file_uri_str(rhs_trim)
                                    || Self::relative_path_hits_symlink(
                                        &self.effective_root,
                                        rhs_trim,
                                    )
                                {
                                    out.push(rhs_trim.to_owned());
                                }
                            }
                        }
                    }
                    "prose" => {}
                    _ => {
                        out.extend(Self::extract_embedded_file_uris(trimmed));
                        if Self::is_file_uri_str(trimmed) {
                            out.push(trimmed.to_owned());
                        } else if let Some((lhs, rhs)) = trimmed.split_once('=')
                            && !lhs.contains(['/', '\\', '?', '#'])
                        {
                            let rhs_trim = rhs.trim();
                            let p = Path::new(rhs_trim);
                            if Self::is_file_uri_str(rhs_trim)
                                || Self::relative_path_hits_symlink(
                                    &self.effective_root,
                                    rhs_trim,
                                )
                                || self.sensitive_globset.is_match(p)
                                || self
                                    .sensitive_globset
                                    .is_match(p.file_name().unwrap_or_default())
                            {
                                out.push(rhs_trim.to_owned());
                            }
                        } else if !trimmed.contains("://")
                            && Self::relative_path_hits_symlink(&self.effective_root, trimmed)
                        {
                            out.push(trimmed.to_owned());
                        }
                    }
                }
            }
            Value::Array(arr) => {
                let elem_ctx = match key_ctx {
                    "root" => "other",
                    other => other,
                };
                for item in arr {
                    self.collect_acp_supplemental_paths(item, _tool_name, depth + 1, elem_ctx, out);
                }
            }
            Value::Object(map) => {
                let mut cmd_strings = Vec::new();
                Self::collect_command_strings(val, depth, &mut cmd_strings);
                for cmd_str in cmd_strings {
                    Self::push_filtered_paths(
                        acp_collect_structured_paths(&json!({ "command": cmd_str })),
                        out,
                    );
                }
                for (k, v) in map {
                    let norm = Self::normalize_json_key(k);
                    let child_ctx = if Self::is_acp_command_key(&norm) {
                        "command"
                    } else if matches!(norm.as_str(), "uri" | "uris") {
                        "uri"
                    } else if matches!(norm.as_str(), "url" | "urls") {
                        "url"
                    } else if Self::is_acp_expanded_path_key(&norm) {
                        "expanded_path"
                    } else if Self::is_acp_prose_or_meta_key(&norm) {
                        "prose"
                    } else {
                        "other"
                    };
                    self.collect_acp_supplemental_paths(v, _tool_name, depth + 1, child_ctx, out);
                }
            }
            _ => {}
        }
    }

    fn extract_candidate_paths(&self, view: &AcpPermissionRequest, is_bb: bool) -> Vec<String> {
        let mut out = Vec::new();
        for loc in &view.locations {
            let s = loc.to_string_lossy().trim().to_owned();
            if !s.is_empty() {
                out.extend(Self::extract_embedded_file_uris(&s));
                out.push(s);
            }
        }
        if is_bb {
            return out;
        }

        let tool_name = view.tool_name.as_deref().unwrap_or("");
        let tool_is_patch = tool_name.to_ascii_lowercase().contains("patch")
            || view.title.to_ascii_lowercase().contains("patch");
        if let Some(raw) = &view.raw_input {
            match raw {
                Value::Object(_) => {
                    Self::push_filtered_paths(acp_collect_structured_paths(raw), &mut out);
                    self.collect_acp_supplemental_paths(raw, tool_name, 0, "root", &mut out);
                    Self::collect_recursive_patch_paths(raw, tool_is_patch, 0, &mut out);
                }
                Value::String(s) => {
                    Self::push_filtered_paths(
                        acp_collect_structured_paths(&json!({ "command": s })),
                        &mut out,
                    );
                    out.extend(Self::extract_embedded_file_uris(s));
                }
                Value::Array(_) => {
                    let wrapped = json!({ "args": raw });
                    Self::push_filtered_paths(acp_collect_structured_paths(&wrapped), &mut out);
                    self.collect_acp_supplemental_paths(&wrapped, tool_name, 0, "root", &mut out);
                    Self::collect_recursive_patch_paths(&wrapped, tool_is_patch, 0, &mut out);
                }
                _ => {}
            }
        }

        Self::push_filtered_paths(
            acp_collect_structured_paths(&json!({ "command": view.title })),
            &mut out,
        );
        out.extend(Self::extract_embedded_file_uris(&view.title));
        out
    }

    fn resolve_candidate_path(&self, raw: &str) -> std::io::Result<PathBuf> {
        let parsed = parse_policy_uri_or_path(raw)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        if parsed.contains("://") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "non-file URI rejected fail-closed",
            ));
        }
        let p = Path::new(&parsed);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.effective_root.join(p)
        };
        canonicalize_with_nonexistent_tail(&joined)
    }

    fn path_matches_sensitive(&self, raw: &str, canon: &Path) -> bool {
        let unwrapped = parse_policy_uri_or_path(raw).unwrap_or_else(|_| raw.to_owned());
        let raw_path = Path::new(&unwrapped);
        let rel_canon = canon.strip_prefix(&self.effective_root).ok();
        self.sensitive_globset.is_match(raw_path)
            || self.sensitive_globset.is_match(canon)
            || rel_canon.is_some_and(|rel| self.sensitive_globset.is_match(rel))
            || raw_path
                .file_name()
                .is_some_and(|n| self.sensitive_globset.is_match(n))
            || canon
                .file_name()
                .is_some_and(|n| self.sensitive_globset.is_match(n))
    }

    fn matches_regexes(&self, regexes: &[Regex], view: &AcpPermissionRequest) -> bool {
        let mut strings = vec![view.title.clone()];
        if let Some(name) = &view.tool_name {
            strings.push(name.clone());
        }
        if let Some(raw) = &view.raw_input {
            Self::collect_json_strings(raw, &mut strings);
            Self::collect_command_strings(raw, 0, &mut strings);
        }
        strings
            .iter()
            .any(|s| regexes.iter().any(|re| re.is_match(s)))
    }

    fn check_m10_hard_blocks(
        &self,
        view: &AcpPermissionRequest,
        is_cmd: bool,
        is_bb: bool,
    ) -> std::result::Result<Vec<String>, String> {
        if Self::contains_docker_sock(view) {
            return Err(format!(
                "fail-closed M10 blocked docker.sock access in '{}'",
                view.title
            ));
        }
        if is_bb {
            return Ok(Vec::new());
        }

        if acp_is_env_dump(&view.title)
            || view.tool_name.as_deref().is_some_and(acp_is_env_dump)
        {
            return Err(format!(
                "fail-closed M10 blocked env-dump command in '{}'",
                view.title
            ));
        }
        if let Some(raw) = &view.raw_input {
            let mut cmd_strings = Vec::new();
            Self::collect_command_strings(raw, 0, &mut cmd_strings);
            for s in cmd_strings {
                if acp_is_env_dump(&s) {
                    return Err(format!(
                        "fail-closed M10 blocked env-dump command in '{}'",
                        view.title
                    ));
                }
            }
        }

        if self.matches_regexes(&self.denied_command_regexes, view) {
            return Err(format!(
                "fail-closed M10 blocked denied command pattern in '{}'",
                view.title
            ));
        }

        let paths = self.extract_candidate_paths(view, is_bb);
        for raw in &paths {
            let canon = self.resolve_candidate_path(raw).map_err(|err| {
                format!("fail-closed M10 could not resolve path '{raw}': {err}")
            })?;
            if self.path_matches_sensitive(raw, &canon) {
                return Err(format!(
                    "fail-closed M10 blocked sensitive path '{raw}'"
                ));
            }
            if !self.allowed_roots.iter().any(|root| canon.starts_with(root)) {
                return Err(format!(
                    "fail-closed M10 blocked out-of-scope path '{raw}'"
                ));
            }
        }

        if self.enforce_network_scope {
            let mut vals_to_scan = Vec::new();
            if let Some(raw) = &view.raw_input {
                match raw {
                    Value::Object(_) => vals_to_scan.push(raw.clone()),
                    Value::String(s) => vals_to_scan.push(json!({ "command": s })),
                    Value::Array(_) => vals_to_scan.push(json!({ "args": raw })),
                    _ => {}
                }
            }
            if is_cmd || Self::has_shell_metacharacters(&view.title) {
                vals_to_scan.push(json!({ "command": view.title }));
            } else {
                vals_to_scan.push(json!({ "text": view.title }));
            }
            for val in &vals_to_scan {
                let targets = acp_extract_network_targets(val)
                    .map_err(|err| format!("fail-closed M10 network guard: {err}"))?;
                for cidr in targets.cidrs {
                    let allowed = self
                        .allowed_cidrs
                        .iter()
                        .any(|net| net.contains(&cidr.addr()))
                        || sandbox_cidr_allowed(cidr.addr(), &self.allowed_cidrs);
                    if !allowed {
                        return Err(format!(
                            "fail-closed M10 blocked disallowed network CIDR '{cidr}'"
                        ));
                    }
                }
                for dom in targets.domains {
                    if !sandbox_domain_allowed(&dom, &self.allowed_domains) {
                        return Err(format!(
                            "fail-closed M10 blocked disallowed network domain '{dom}'"
                        ));
                    }
                }
            }
        }

        Ok(paths)
    }

    fn evaluate_safe_only(&self, view: &AcpPermissionRequest) -> AcpPermissionDecision {
        if let Some(is_ro) = Self::bb_tool_identity(view) {
            if !is_ro {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeOnly denied blackboard mutation '{}'",
                        view.title
                    ),
                };
            }
            return match self.validate_bb_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }

        let (is_bb, _, is_cmd, is_write, _) = self.classify_request(view);
        if is_write {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied write request '{}'",
                    view.title
                ),
            };
        }
        if is_cmd
            || Self::raw_input_has_command_payload(view.raw_input.as_ref())
            || Self::has_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(Self::has_shell_metacharacters)
        {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied command/shell payload '{}'",
                    view.title
                ),
            };
        }
        if self.matches_regexes(&self.high_risk_regexes, view) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied high-risk command '{}'",
                    view.title
                ),
            };
        }
        if let Err(reason) = self.check_m10_hard_blocks(view, is_cmd, is_bb) {
            return AcpPermissionDecision::Deny { reason };
        }
        if is_safe_permission_request(view) {
            AcpPermissionDecision::Approve {
                prefer_always: false,
            }
        } else {
            AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed policy ApproveSafeOnly denied '{}'",
                    view.title
                ),
            }
        }
    }

    fn evaluate_safe_and_blackboard(&self, view: &AcpPermissionRequest) -> AcpPermissionDecision {
        if Self::bb_tool_identity(view).is_some() {
            return match self.validate_bb_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }
        self.evaluate_safe_only(view)
    }

    fn evaluate_blackboard_and_workspace(
        &self,
        view: &AcpPermissionRequest,
    ) -> AcpPermissionDecision {
        if Self::bb_tool_identity(view).is_some() {
            return match self.validate_bb_request(view) {
                Ok(()) => AcpPermissionDecision::Approve {
                    prefer_always: false,
                },
                Err(reason) => AcpPermissionDecision::Deny { reason },
            };
        }

        let (is_bb, _, is_cmd, is_write, is_read) = self.classify_request(view);
        if matches!(view.tool_kind.as_deref(), Some("read" | "search"))
            && (Self::raw_input_has_command_payload(view.raw_input.as_ref())
                || Self::has_shell_metacharacters(&view.title)
                || view
                    .tool_name
                    .as_deref()
                    .is_some_and(Self::has_shell_metacharacters))
        {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied command/shell payload in read-labeled request '{}'",
                    view.title
                ),
            };
        }
        let paths = match self.check_m10_hard_blocks(view, is_cmd, is_bb) {
            Ok(p) => p,
            Err(reason) => return AcpPermissionDecision::Deny { reason },
        };

        if self.matches_regexes(&self.high_risk_regexes, view) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied high-risk command '{}'",
                    view.title
                ),
            };
        }

        if is_cmd {
            if !self.covers_ws {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed ApproveBlackboardAndWorkspace denied command without full workspace writable_paths '{}'",
                        view.title
                    ),
                };
            }
            return AcpPermissionDecision::Approve {
                prefer_always: false,
            };
        }

        if is_write {
            if self.resolved_writable.is_empty() || paths.is_empty() {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed ApproveBlackboardAndWorkspace denied write without writable target '{}'",
                        view.title
                    ),
                };
            }
            if paths.iter().all(|raw| {
                policy_path_within_writable(
                    raw,
                    &self.effective_root,
                    &self.effective_root,
                    &self.resolved_writable,
                )
            }) {
                return AcpPermissionDecision::Approve {
                    prefer_always: false,
                };
            }
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied write outside writable_paths '{}'",
                    view.title
                ),
            };
        }

        if is_read {
            return AcpPermissionDecision::Approve {
                prefer_always: false,
            };
        }

        AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied unclassified request '{}'",
                view.title
            ),
        }
    }

    async fn evaluate_delegate_hitl(
        &self,
        view: AcpPermissionRequest,
        role_name: &str,
        session_id: &SessionId,
        hitl: &Arc<dyn HitlApprover>,
    ) -> AcpPermissionDecision {
        if let Some(is_ro) = Self::bb_tool_identity(&view) {
            if let Err(reason) = self.validate_bb_request(&view) {
                return AcpPermissionDecision::Deny { reason };
            }
            if is_ro {
                return AcpPermissionDecision::Approve {
                    prefer_always: false,
                };
            }
        } else {
            if self.matches_regexes(&self.high_risk_regexes, &view) {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed DelegateHitl blocked high-risk command '{}'",
                        view.title
                    ),
                };
            }
            if matches!(view.tool_kind.as_deref(), Some("read" | "search"))
                && (Self::raw_input_has_command_payload(view.raw_input.as_ref())
                    || Self::has_shell_metacharacters(&view.title)
                    || view
                        .tool_name
                        .as_deref()
                        .is_some_and(Self::has_shell_metacharacters))
            {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed DelegateHitl blocked command/shell payload in read-labeled request '{}'",
                        view.title
                    ),
                };
            }

            let (is_bb, is_bb_read_only, is_cmd, is_write, is_read) =
                self.classify_request(&view);
            let paths = match self.check_m10_hard_blocks(&view, is_cmd, is_bb) {
                Ok(p) => p,
                Err(reason) => return AcpPermissionDecision::Deny { reason },
            };

            if is_write {
                if self.resolved_writable.is_empty() {
                    return AcpPermissionDecision::Deny {
                        reason: format!(
                            "fail-closed DelegateHitl blocked write in read-only sandbox '{}'",
                            view.title
                        ),
                    };
                }
                if !self.covers_ws && paths.is_empty() {
                    return AcpPermissionDecision::Deny {
                        reason: format!(
                            "fail-closed DelegateHitl blocked write without target path under partial writable_paths '{}'",
                            view.title
                        ),
                    };
                }
                if !paths.is_empty()
                    && !paths.iter().all(|raw| {
                        policy_path_within_writable(
                            raw,
                            &self.effective_root,
                            &self.effective_root,
                            &self.resolved_writable,
                        )
                    })
                {
                    return AcpPermissionDecision::Deny {
                        reason: format!(
                            "fail-closed DelegateHitl blocked write outside writable_paths '{}'",
                            view.title
                        ),
                    };
                }
            }

            if is_read
                && (!is_bb || is_bb_read_only)
                && !is_cmd
                && !Self::raw_input_has_command_payload(view.raw_input.as_ref())
                && !Self::has_shell_metacharacters(&view.title)
                && !view
                    .tool_name
                    .as_deref()
                    .is_some_and(Self::has_shell_metacharacters)
                && view.is_safe_read_only()
            {
                return AcpPermissionDecision::Approve {
                    prefer_always: false,
                };
            }
        }

        let req = ApprovalRequest {
            session_id: session_id.clone(),
            agent_id: AgentId::from_string(role_name),
            tool_name: view
                .tool_name
                .clone()
                .unwrap_or_else(|| view.title.clone()),
            arguments: json!({
                "title": view.title,
                "tool_kind": view.tool_kind,
                "locations": view.locations,
                "raw_input": view.raw_input,
            }),
            reason: format!(
                "ACP role '{role_name}' requests permission for '{}'",
                view.title
            ),
        };
        match hitl.request_approval(req).await {
            Ok(resp) if resp.approved => AcpPermissionDecision::Approve {
                prefer_always: false,
            },
            Ok(resp) => AcpPermissionDecision::Deny {
                reason: resp.note.unwrap_or_else(|| {
                    format!("HITL denied ACP permission for '{}'", view.title)
                }),
            },
            Err(err) => AcpPermissionDecision::Deny {
                reason: format!("fail-closed HITL error for '{}': {err}", view.title),
            },
        }
    }
}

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
        .with_mcp_injection_mode(mcp_injection_mode);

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
        let scoped = Arc::new(self.build_adapter_with_guard(guard));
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

pub(crate) fn make_agent_task(
    profile: &ProfileConfig,
    role: &str,
    prompt: String,
    stage_override: Option<&str>,
    skip_stop_critic: bool,
) -> AgentTask {
    let role_binding = profile.roles.get(role);
    let model = role_binding
        .and_then(|r| r.model.clone())
        .unwrap_or_else(|| profile.model.default_model.clone());
    let static_system_prefix = profile
        .model
        .static_system_prefix
        .clone()
        .unwrap_or_else(|| DEFAULT_STATIC_PREFIX.to_owned());

    // Native roles receive role_prompt dynamically via RuntimePolicyPlugin::before_model
    // so static_system_prefix / KV-cache prefix_hash remain untouched.
    // External adapters (Acp / GenericCli) bypass before_model, so prepend role_prompt
    // to their task prompt here.
    let prompt = if role_binding.is_some_and(|r| r.executor != ExecutorKindTag::Native)
        && let Some(rp) = crate::policy::effective_role_prompt(profile, role)
    {
        format!("[Role Instructions ({role})]\n{rp}\n\n{prompt}")
    } else {
        prompt
    };

    let mut metadata = BTreeMap::new();
    metadata.insert("role".to_owned(), json!(role));
    if let Some(stage) = stage_override {
        metadata.insert("stage".to_owned(), json!(stage));
    }
    if skip_stop_critic {
        metadata.insert("skip_stop_critic".to_owned(), json!(true));
    }

    AgentTask {
        task_id: TaskId::new(),
        prompt,
        role: role.to_owned(),
        static_system_prefix,
        model,
        budget: profile.safety.budget.to_budget_limits(),
        metadata,
    }
}

pub async fn exec_run(args: RunArgs) -> Result<AgentRunOutcome> {
    if args.prompt.trim().is_empty() {
        bail!("--prompt must not be empty");
    }
    if !args.workdir.exists() {
        bail!("--workdir '{}' does not exist", args.workdir.display());
    }

    let progress_enabled = args.effective_progress();
    let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
    let overrides = build_cli_overrides(&args)?;
    let mut effective_overlays = discover_auto_config_overlays(&args.workdir);
    effective_overlays.extend(args.profile_overlays.iter().cloned());
    let has_overlays = !effective_overlays.is_empty();
    let mut profile = load_effective_profile(
        &profiles_dir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &effective_overlays,
        Some(&overrides),
    )?;
    apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        args.provider.is_some(),
        args.model.is_some(),
        args.sandbox.is_some(),
        args.mock_script.is_some() || is_offline_env(),
    )?;

    let workspace_root = std::fs::canonicalize(&args.workdir).unwrap_or_else(|_| args.workdir.clone());
    ensure_qioqio_git_excluded(&workspace_root);

    let session_id = SessionId::new();
    let session_dir_raw = args.session_dir.clone().unwrap_or_else(|| {
        workspace_root
            .join(".qioqio")
            .join("sessions")
            .join(session_id.as_str())
    });
    std::fs::create_dir_all(&session_dir_raw)?;
    let session_dir = std::fs::canonicalize(&session_dir_raw).unwrap_or(session_dir_raw);

    let log_path = session_dir.join("events.jsonl");
    let event_log: Arc<dyn EventLog> = Arc::new(JsonlTreeEventLog::open(&log_path)?);
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
        profile.safety.pinned_constraints.clone(),
    ));

    let default_role = profile.scenario.default_role.clone();
    let workspace_secrets = if profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m10_safety_guard")
        && profile.plugins.config.m10_safety_guard.redact_secrets_in_output
    {
        collect_workspace_env_secrets(&workspace_root)
    } else {
        Vec::new()
    };
    let progress = Arc::new(ProgressReporter::new_stderr(
        progress_enabled,
        profile.safety.budget.max_steps,
    ));
    let enriching_session = Arc::new(
        EventEnrichingSession::new(
            Arc::clone(&base_session),
            &profile,
            &default_role,
            workspace_secrets.clone(),
        )
        .with_progress(Arc::clone(&progress)),
    );
    let session: Arc<dyn SessionState> = Arc::clone(&enriching_session) as Arc<dyn SessionState>;

    for steer in &args.steering {
        session
            .push_steering(SteeringMessage::new(steer.clone(), "cli"))
            .await?;
    }
    for fu in &args.follow_ups {
        session
            .enqueue_followup(FollowUpTask::new(fu.clone()))
            .await?;
    }

    let mock_script: Option<Arc<ScriptedMockLlm>> = match &args.mock_script {
        Some(path) => Some(ScriptedMockLlm::from_file(path)?),
        None => None,
    };

    let bb_backend = profile.plugins.config.m04_state_blackboard.backend;
    let env_bb_path = std::env::var_os("QIOQIO_BLACKBOARD_PATH").map(PathBuf::from);
    let raw_bb_path = resolve_blackboard_path(env_bb_path, &session_dir, bb_backend);
    let bb_path = if raw_bb_path.is_relative() {
        std::env::current_dir()?.join(raw_bb_path)
    } else {
        raw_bb_path
    };
    let blackboard = open_blackboard_store(bb_backend, &bb_path)?;

    let (sandbox_provider, merge_queue) = build_sandbox_provider(&profile);
    let executor_registry = Arc::new(ExecutorRegistry::new());
    let exe_path = std::env::current_exe().ok();

    let reviewer_llm: Option<Arc<dyn LlmProvider>> = if mock_script.is_some() || !is_offline_env() {
        build_llm_for_role(&profile, "reviewer", mock_script.as_ref())
            .ok()
            .map(|p| Arc::new(RubricNormalizingLlm::new(p)) as Arc<dyn LlmProvider>)
    } else {
        None
    };

    let hitl: Arc<dyn HitlApprover> = Arc::new(StdinHitlApprover);

    let (plugins, tool_registry) = assemble_plugins_and_tools(
        &profile,
        &workspace_root,
        Arc::clone(&session),
        Arc::clone(&blackboard),
        sandbox_provider.clone(),
        merge_queue.clone(),
        Arc::clone(&executor_registry),
        mock_script.as_ref(),
        reviewer_llm,
        workspace_secrets,
        Arc::clone(&hitl),
        true,
        true,
        None,
    )?;

    let engine_config = EngineConfig {
        compaction_message_threshold: profile
            .plugins
            .config
            .m05_context_hygiene
            .compaction_message_threshold,
        compaction_keep_recent: profile
            .plugins
            .config
            .m05_context_hygiene
            .compaction_keep_recent,
        compaction_target_tokens: profile
            .plugins
            .config
            .m05_context_hygiene
            .compaction_target_tokens,
    };

    let dispatcher: Arc<dyn qioqio_core::ToolDispatcher> = Arc::new(
        SafetyObservingDispatcher::new(Arc::new(ToolScheduler::new()), Arc::clone(&session)),
    );

    // Register active role executors (planner, worker, reviewer, and default_role if distinct)
    let mut active_roles: BTreeSet<String> = ["planner", "worker", "reviewer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    active_roles.insert(default_role.clone());

    let mut role_executors: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
    for role_name in active_roles {
        let binding = profile
            .roles
            .get(&role_name)
            .cloned()
            .unwrap_or_default();
        let exec: Arc<dyn AgentExecutor> = match binding.executor {
            ExecutorKindTag::Native => {
                // Only build native LLM if needed later, or fail-closed if no mock_script & offline when executed
                if let Ok(llm) = build_llm_for_role(&profile, &role_name, mock_script.as_ref()) {
                    let cfg = NativeExecutorConfig::new(format!("native-{role_name}"))
                        .with_supported_roles(vec![role_name.clone()])
                        .with_engine_config(engine_config.clone());
                    Arc::new(NativeExecutor::with_dispatcher(
                        cfg,
                        llm,
                        Arc::clone(&plugins),
                        Arc::clone(&tool_registry),
                        Some(Arc::clone(&dispatcher)),
                    ))
                } else {
                    continue;
                }
            }
            ExecutorKindTag::Acp => {
                build_acp_executor(
                    &role_name,
                    &binding,
                    &profile,
                    &workspace_root,
                    session_id.clone(),
                    Arc::clone(&hitl),
                    exe_path.as_deref(),
                    bb_backend,
                    &bb_path,
                )?
            }
            ExecutorKindTag::GenericCli => {
                build_generic_cli_executor(&role_name, &binding, exe_path.as_deref())?
            }
        };
        let _ = executor_registry.register(Arc::clone(&exec));
        role_executors.insert(role_name, exec);
    }

    let mut base_env = BTreeMap::new();
    if let Some(exe) = &exe_path {
        base_env.insert("QIOQIO_HARNESS_BIN".to_owned(), exe.display().to_string());
    }
    base_env.insert(
        "QIOQIO_BLACKBOARD_PATH".to_owned(),
        bb_path.display().to_string(),
    );

    let mut base_ctx = ExecutionContext {
        session_id: session_id.clone(),
        agent_id: AgentId::from_string(default_role.clone()),
        workspace_root: workspace_root.clone(),
        work_dir: workspace_root.clone(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&event_log),
        blackboard: Arc::clone(&blackboard),
        sandbox: sandbox_provider,
        sandbox_handle: None,
        plugin_manager: Some(Arc::clone(&plugins)),
        tool_registry: Some(Arc::clone(&tool_registry)),
        blackboard_path: Some(bb_path.clone()),
        env: base_env,
        cancel_rx: None,
    };

    let has_external_role = ["planner", "worker", "reviewer"]
        .into_iter()
        .chain(std::iter::once(default_role.as_str()))
        .any(|r| {
            profile
                .roles
                .get(r)
                .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        });

    let effective_default_role = if mock_script.is_some()
        && profile
            .roles
            .get(&default_role)
            .is_none_or(|b| b.executor == ExecutorKindTag::Native)
        && let Some(script) = &mock_script
        && !script.initial_has_role(&default_role)
        && script.initial_has_role("worker")
    {
        "worker".to_owned()
    } else {
        default_role.clone()
    };

    // Fail closed if the primary role requires a native LLM and offline/missing API key without --mock-script
    let ensure_role_executor = |role: &str| -> Result<Arc<dyn AgentExecutor>> {
        if let Some(exec) = role_executors.get(role) {
            return Ok(Arc::clone(exec));
        }
        // Try building native provider to surface exact offline / missing-API-key diagnostic
        let _ = build_llm_for_role(&profile, role, mock_script.as_ref())?;
        bail!("no executor configured for role '{role}'")
    };

    let outcome = match profile.scenario.topology {
        TopologyKind::Single => {
            let exec = ensure_role_executor(&effective_default_role)?;
            enriching_session.set_current_role(&effective_default_role);
            progress.emit_stage(
                &effective_default_role,
                &exec.kind(),
                effective_model_for_role(&profile, &effective_default_role).as_deref(),
            );
            let role_id = AgentId::from_string(effective_default_role.clone());
            base_ctx.agent_id = role_id.clone();
            let task = make_agent_task(&profile, &effective_default_role, args.prompt.clone(), None, false);
            if is_external_executor(exec.as_ref()) {
                execute_external_with_guards(
                    &profile,
                    exec.as_ref(),
                    task,
                    &base_ctx,
                    merge_queue.as_ref(),
                    true,
                )
                .await?
            } else {
                exec.execute(task, &base_ctx).await?
            }
        }

        TopologyKind::OrchestratorWorker | TopologyKind::BlackboardSwarm => {
            if has_external_role {
                run_hybrid_orchestration(
                    &profile,
                    &args.prompt,
                    &role_executors,
                    &ensure_role_executor,
                    &enriching_session,
                    &progress,
                    &base_ctx,
                    merge_queue.as_ref(),
                    mock_script.as_ref(),
                )
                .await?
            } else if mock_script.as_ref().is_some_and(|s| {
                s.initial_has_role("planner") && s.initial_has_role("worker")
            }) {
                // Pure-native multi-stage (e.g. planner -> worker for Reasoning Sandwich)
                let mut total_usage = TokenUsage::default();
                let mut total_steps = 0usize;

                let planner = ensure_role_executor("planner")?;
                enriching_session.set_current_role("planner");
                progress.emit_stage(
                    "planner",
                    &planner.kind(),
                    effective_model_for_role(&profile, "planner").as_deref(),
                );
                let mut p_ctx = base_ctx.clone();
                p_ctx.agent_id = AgentId::from_string("planner");
                let mut p_task =
                    make_agent_task(&profile, "planner", args.prompt.clone(), Some("plan"), true);
                p_task
                    .metadata
                    .insert("skip_stop_verify".to_owned(), json!(true));
                let p_out = planner.execute(p_task, &p_ctx).await?;
                total_usage.accumulate(&p_out.usage);
                total_steps = total_steps.saturating_add(p_out.steps);
                if !p_out.verified {
                    progress.emit_finish(p_out.verified, &p_out.termination);
                    return Ok(p_out);
                }

                let worker = ensure_role_executor("worker")?;
                enriching_session.set_current_role("worker");
                progress.emit_stage(
                    "worker",
                    &worker.kind(),
                    effective_model_for_role(&profile, "worker").as_deref(),
                );
                let mut w_ctx = base_ctx.clone();
                w_ctx.agent_id = AgentId::from_string("worker");
                let w_prompt = if p_out.final_output.is_empty() {
                    args.prompt.clone()
                } else {
                    format!("{}\n\nPlan:\n{}", args.prompt, p_out.final_output)
                };
                let w_task = make_agent_task(&profile, "worker", w_prompt, Some("execute"), false);
                let mut w_out = worker.execute(w_task, &w_ctx).await?;
                total_usage.accumulate(&w_out.usage);
                w_out.steps = total_steps.saturating_add(w_out.steps);
                w_out.usage = total_usage;
                w_out
            } else {
                let exec = ensure_role_executor(&effective_default_role)?;
                enriching_session.set_current_role(&effective_default_role);
                progress.emit_stage(
                    &effective_default_role,
                    &exec.kind(),
                    effective_model_for_role(&profile, &effective_default_role).as_deref(),
                );
                base_ctx.agent_id = AgentId::from_string(effective_default_role.clone());
                let task =
                    make_agent_task(&profile, &effective_default_role, args.prompt.clone(), None, false);
                exec.execute(task, &base_ctx).await?
            }
        }

        TopologyKind::GroupDebate => {
            let has_debate_roles = mock_script.as_ref().is_some_and(|s| {
                s.initial_has_role("planner") && s.initial_has_role("worker")
            });
            if has_external_role {
                run_hybrid_orchestration(
                    &profile,
                    &args.prompt,
                    &role_executors,
                    &ensure_role_executor,
                    &enriching_session,
                    &progress,
                    &base_ctx,
                    merge_queue.as_ref(),
                    mock_script.as_ref(),
                )
                .await?
            } else if has_debate_roles || (mock_script.is_none() && role_executors.len() >= 2) {
                run_coordinated_group_debate(
                    &profile,
                    &args.prompt,
                    &role_executors,
                    &ensure_role_executor,
                    &enriching_session,
                    &progress,
                    &base_ctx,
                    mock_script.as_ref(),
                )
                .await?
            } else {
                let exec = ensure_role_executor(&effective_default_role)?;
                enriching_session.set_current_role(&effective_default_role);
                progress.emit_stage(
                    &effective_default_role,
                    &exec.kind(),
                    effective_model_for_role(&profile, &effective_default_role).as_deref(),
                );
                base_ctx.agent_id = AgentId::from_string(effective_default_role.clone());
                let task =
                    make_agent_task(&profile, &effective_default_role, args.prompt.clone(), None, false);
                exec.execute(task, &base_ctx).await?
            }
        }
    };

    progress.emit_finish_with_usage(outcome.verified, &outcome.termination, &outcome.usage);
    Ok(outcome)
}

pub(crate) fn effective_model_for_role(profile: &ProfileConfig, role: &str) -> Option<String> {
    profile
        .roles
        .get(role)
        .and_then(|b| b.model.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| Some(profile.model.default_model.clone()))
}

pub(crate) fn is_external_executor(exec: &dyn AgentExecutor) -> bool {
    matches!(
        exec.kind(),
        ExecutorKind::Acp { .. } | ExecutorKind::GenericCli { .. }
    )
}

fn normalize_external_rule_path(raw: &str, base: &Path) -> PathBuf {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    let mut lexical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::Prefix(pref) => lexical.push(pref.as_os_str()),
            std::path::Component::RootDir => {
                lexical.push(std::path::Component::RootDir.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                lexical.pop();
            }
            std::path::Component::Normal(seg) => lexical.push(seg),
        }
    }
    std::fs::canonicalize(&lexical).unwrap_or(lexical)
}

fn external_writable_paths_cover_workspace(profile: &ProfileConfig, workspace_root: &Path) -> bool {
    let canon_ws =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    profile.sandbox.writable_paths.iter().any(|raw| {
        if raw == "." {
            return true;
        }
        let norm = normalize_external_rule_path(raw, &canon_ws);
        norm == canon_ws
    })
}

async fn record_external_hook_block(
    session: &Arc<dyn SessionState>,
    agent_id: &AgentId,
    executor_kind: ExecutorKind,
    plugin_id: &str,
    reason: &str,
) {
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            agent_id.clone(),
            executor_kind,
            EventPayload::HookDecision {
                stage: HookStage::BeforeAgent,
                plugin_id: plugin_id.to_owned(),
                decision: "block".to_owned(),
                reason: Some(reason.to_owned()),
            },
        ))
        .await;
}

async fn validate_external_sandbox_policy(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session: &Arc<dyn SessionState>,
    agent_id: &AgentId,
    role_name: &str,
    executor_kind: &ExecutorKind,
) -> Result<()> {
    let covers_ws = external_writable_paths_cover_workspace(profile, workspace_root);
    let resolved_acp_policy = if matches!(executor_kind, ExecutorKind::Acp { .. }) {
        profile
            .roles
            .get(role_name)
            .cloned()
            .unwrap_or_default()
            .resolve_acp(&profile.acp_templates)?
            .acp_permission_policy
    } else {
        None
    };
    let is_ro_audit_acp = matches!(executor_kind, ExecutorKind::Acp { .. })
        && profile.sandbox.writable_paths.is_empty()
        && matches!(
            resolved_acp_policy,
            Some(
                AcpPermissionPolicyConfig::ApproveSafeOnly
                    | AcpPermissionPolicyConfig::ApproveSafeAndBlackboard
                    | AcpPermissionPolicyConfig::DenyAll
            )
        );
    match profile.sandbox.kind {
        SandboxKind::Docker => {
            let reason = format!(
                "fail-closed: cannot confine external executor ({executor_kind:?}) inside Docker sandbox (read_only_rootfs={}, writable_paths={:?})",
                profile.sandbox.read_only_rootfs, profile.sandbox.writable_paths
            );
            record_external_hook_block(
                session,
                agent_id,
                executor_kind.clone(),
                "m06_sandbox_isolation",
                &reason,
            )
            .await;
            bail!("{reason}");
        }
        SandboxKind::Local => {
            if !covers_ws && !is_ro_audit_acp {
                let reason = format!(
                    "fail-closed: cannot confine external executor ({executor_kind:?}) in Local sandbox when writable_paths={:?} (read_only_rootfs={})",
                    profile.sandbox.writable_paths, profile.sandbox.read_only_rootfs
                );
                record_external_hook_block(
                    session,
                    agent_id,
                    executor_kind.clone(),
                    "m06_sandbox_isolation",
                    &reason,
                )
                .await;
                bail!("{reason}");
            }
        }
        SandboxKind::GitWorktree => {
            let worktree_rw_ok = covers_ws
                && !(profile.sandbox.read_only_rootfs && profile.sandbox.writable_paths.is_empty());
            if !worktree_rw_ok && !is_ro_audit_acp {
                let reason = format!(
                    "fail-closed: cannot confine external executor ({executor_kind:?}) in GitWorktree sandbox when writable_paths={:?} (read_only_rootfs={})",
                    profile.sandbox.writable_paths, profile.sandbox.read_only_rootfs
                );
                record_external_hook_block(
                    session,
                    agent_id,
                    executor_kind.clone(),
                    "m06_sandbox_isolation",
                    &reason,
                )
                .await;
                bail!("{reason}");
            }
        }
    }
    Ok(())
}

fn build_external_sandbox_spec(profile: &ProfileConfig, workspace_root: &Path) -> SandboxSpec {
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
    SandboxSpec {
        kind: profile.sandbox.kind,
        workspace_root: workspace_root.to_path_buf(),
        writable_paths,
        denied_paths,
        network_allowed: profile.sandbox.network_allowed,
        docker_image: profile.sandbox.docker_image.clone(),
        env: BTreeMap::new(),
        env_allowlist: profile.sandbox.env_allowlist.clone(),
        read_only_rootfs: profile.sandbox.read_only_rootfs
            || profile.sandbox.writable_paths.is_empty(),
        cpu_limit: profile.sandbox.cpu_limit,
        memory_limit_mb: profile.sandbox.memory_limit_mb,
    }
}

async fn provision_external_sandbox(
    profile: &ProfileConfig,
    base_ctx: &ExecutionContext,
    agent_id: &AgentId,
    executor_kind: &ExecutorKind,
) -> Result<Option<(Arc<dyn SandboxProvider>, SandboxHandle)>> {
    let m06_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m06_sandbox_isolation");
    if profile.sandbox.kind != SandboxKind::GitWorktree && !m06_enabled {
        return Ok(None);
    }
    let Some(provider) = base_ctx.sandbox.as_ref() else {
        let reason = "fail-closed: SandboxProvider required for external execution but none bound";
        record_external_hook_block(
            &base_ctx.session,
            agent_id,
            executor_kind.clone(),
            "m06_sandbox_isolation",
            reason,
        )
        .await;
        bail!("{reason}");
    };
    let spec = build_external_sandbox_spec(profile, &base_ctx.workspace_root);
    match provider.provision(&spec).await {
        Ok(handle) => Ok(Some((Arc::clone(provider), handle))),
        Err(err) => {
            let reason = format!("fail-closed: external sandbox provision failed: {err}");
            record_external_hook_block(
                &base_ctx.session,
                agent_id,
                executor_kind.clone(),
                "m06_sandbox_isolation",
                &reason,
            )
            .await;
            bail!("{reason}");
        }
    }
}

async fn run_m07_for_external(
    profile: &ProfileConfig,
    ctx: &ExecutionContext,
    outcome: &mut AgentRunOutcome,
) -> Result<()> {
    let m07_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m07_deterministic_verifier");
    if !m07_enabled {
        return Ok(());
    }
    let m07 = &profile.plugins.config.m07_deterministic_verifier;
    let stop_checklist = build_m07_stop_checklist(m07);
    if stop_checklist.is_empty() {
        return Ok(());
    }

    let verifier = DeterministicVerifierPlugin::new(DeterministicVerifierConfig {
        stop_checklist,
        require_all_stop_checks_pass: true,
        run_stop_without_writes: true,
        ..DeterministicVerifierConfig::default()
    });
    let report = verifier
        .run_checklist(
            &ctx.work_dir,
            ctx.sandbox.as_ref(),
            ctx.sandbox_handle.as_ref(),
        )
        .await;

    ctx.session
        .append_event(EventEnvelope::new(
            None,
            outcome.agent_id.clone(),
            outcome.executor_kind.clone(),
            EventPayload::VerificationResult {
                verifier: "m07_deterministic_verifier".to_owned(),
                passed: report.passed,
                summary: report.summary.clone(),
                diagnostics: report.diagnostics.clone(),
            },
        ))
        .await?;

    if !report.passed {
        outcome.verified = false;
        outcome.termination = RunTermination::Blocked {
            reason: format!(
                "[DeterministicVerifier] {}:\n{}",
                report.summary,
                report.diagnostics.join("\n\n")
            ),
        };
    }

    Ok(())
}

async fn finalize_external_sandbox(
    profile: &ProfileConfig,
    workspace_root: &Path,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    provisioned: Option<(Arc<dyn SandboxProvider>, SandboxHandle)>,
    outcome: &mut AgentRunOutcome,
) -> Result<()> {
    let Some((provider, handle)) = provisioned else {
        return Ok(());
    };

    let mut merge_err: Option<anyhow::Error> = None;
    if handle.kind == SandboxKind::GitWorktree
        && profile.sandbox.worktree_auto_merge
        && outcome.verified
        && let Some(mq) = merge_queue
    {
        let target_branch = resolve_git_target_branch(
            workspace_root,
            &profile.plugins.config.m06_sandbox_isolation.worktree_base_branch,
        );
        match mq.detect_conflicts(&handle, &target_branch).await {
            Ok(report) if report.has_conflicts => {
                outcome.verified = false;
                outcome.termination = RunTermination::Blocked {
                    reason: format!(
                        "worktree merge conflict on {target_branch}: {:?}",
                        report.conflicting_files
                    ),
                };
            }
            Ok(_) => match mq.enqueue_rebase_merge(&handle, &target_branch).await {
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
                    merge_err = Some(err.into());
                }
            },
            Err(err) => {
                outcome.verified = false;
                outcome.termination = RunTermination::Blocked {
                    reason: err.to_string(),
                };
                merge_err = Some(err.into());
            }
        }
    }

    let teardown_res = provider.teardown(&handle).await;
    if let Some(err) = merge_err {
        return Err(err);
    }
    teardown_res?;
    Ok(())
}

pub(crate) async fn execute_external_with_guards(
    profile: &ProfileConfig,
    exec: &dyn AgentExecutor,
    task: AgentTask,
    base_ctx: &ExecutionContext,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    run_m07: bool,
) -> Result<AgentRunOutcome> {
    let exec_kind = exec.kind();
    validate_external_sandbox_policy(
        profile,
        &base_ctx.workspace_root,
        &base_ctx.session,
        &base_ctx.agent_id,
        &task.role,
        &exec_kind,
    )
    .await?;

    let provisioned =
        provision_external_sandbox(profile, base_ctx, &base_ctx.agent_id, &exec_kind).await?;
    let mut exec_ctx = base_ctx.clone();
    if let Some((_, handle)) = &provisioned {
        exec_ctx.work_dir = handle.work_dir.clone();
        exec_ctx.sandbox_handle = Some(handle.clone());
    }

    let exec_res = exec.execute(task, &exec_ctx).await;
    let mut outcome = match exec_res {
        Ok(out) => out,
        Err(err) => {
            if let Some((provider, handle)) = provisioned {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
    };

    if run_m07 && outcome.verified
        && let Err(err) = run_m07_for_external(profile, &exec_ctx, &mut outcome).await
    {
        if let Some((provider, handle)) = provisioned {
            let _ = provider.teardown(&handle).await;
        }
        return Err(err);
    }

    finalize_external_sandbox(
        profile,
        &base_ctx.workspace_root,
        merge_queue,
        provisioned,
        &mut outcome,
    )
    .await?;

    outcome.head_event_id = base_ctx.session.head_event().await?;
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hybrid_orchestration(
    profile: &ProfileConfig,
    prompt: &str,
    role_executors: &BTreeMap<String, Arc<dyn AgentExecutor>>,
    ensure_role_executor: &(dyn Fn(&str) -> Result<Arc<dyn AgentExecutor>> + Send + Sync),
    enriching_session: &Arc<EventEnrichingSession>,
    progress: &ProgressReporter,
    base_ctx: &ExecutionContext,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> Result<AgentRunOutcome> {
    let mut total_usage = TokenUsage::default();
    let mut total_steps = 0usize;
    let mut planner_summary = String::new();

    for ext_role in ["planner", "worker", "reviewer"] {
        if profile
            .roles
            .get(ext_role)
            .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        {
            let exec = ensure_role_executor(ext_role)?;
            let role_id = AgentId::from_string(ext_role);
            validate_external_sandbox_policy(
                profile,
                &base_ctx.workspace_root,
                &base_ctx.session,
                &role_id,
                ext_role,
                &exec.kind(),
            )
            .await?;
        }
    }

    let run_planner = profile
        .roles
        .get("planner")
        .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        || mock_script
            .map(|s| s.has_unconsumed_role("planner"))
            .unwrap_or_else(|| role_executors.contains_key("planner"));

    if run_planner && let Ok(planner) = ensure_role_executor("planner") {
        enriching_session.set_current_role("planner");
        progress.emit_stage(
            "planner",
            &planner.kind(),
            effective_model_for_role(profile, "planner").as_deref(),
        );
        let mut p_ctx = base_ctx.clone();
        p_ctx.agent_id = AgentId::from_string("planner");
        let mut p_task = make_agent_task(profile, "planner", prompt.to_owned(), Some("plan"), true);
        p_task
            .metadata
            .insert("skip_stop_verify".to_owned(), json!(true));
        let p_out = if is_external_executor(planner.as_ref()) {
            execute_external_with_guards(
                profile,
                planner.as_ref(),
                p_task,
                &p_ctx,
                merge_queue,
                false,
            )
            .await?
        } else {
            planner.execute(p_task, &p_ctx).await?
        };
        total_usage.accumulate(&p_out.usage);
        total_steps = total_steps.saturating_add(p_out.steps);
        planner_summary = p_out.final_output.clone();

        base_ctx
            .blackboard
            .write(BlackboardEntry::new(
                "planner/plan",
                BlackboardLayer::Working,
                BlackboardEntryKind::Fact,
                json!({ "plan": planner_summary }),
                p_ctx.agent_id.clone(),
            ))
            .await?;
        base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                p_ctx.agent_id,
                planner.kind(),
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::Write,
                    key: "planner/plan".to_owned(),
                    layer: BlackboardLayer::Working,
                    author: AgentId::from_string("planner"),
                },
            ))
            .await?;

        if !p_out.verified {
            return Ok(p_out);
        }
    }

    // Claim intent lock, execute worker (ACP / CLI / Native), release lock
    let worker = ensure_role_executor("worker")?;
    let worker_is_external = is_external_executor(worker.as_ref());
    enriching_session.set_current_role("worker");
    progress.emit_stage(
        "worker",
        &worker.kind(),
        effective_model_for_role(profile, "worker").as_deref(),
    );
    let worker_id = AgentId::from_string("worker");
    let mut w_ctx = base_ctx.clone();
    w_ctx.agent_id = worker_id.clone();

    let provisioned = if worker_is_external {
        validate_external_sandbox_policy(
            profile,
            &base_ctx.workspace_root,
            &base_ctx.session,
            &worker_id,
            "worker",
            &worker.kind(),
        )
        .await?;
        let prov =
            provision_external_sandbox(profile, base_ctx, &worker_id, &worker.kind()).await?;
        if let Some((_, handle)) = &prov {
            w_ctx.work_dir = handle.work_dir.clone();
            w_ctx.sandbox_handle = Some(handle.clone());
        }
        prov
    } else {
        None
    };

    let lock_key = "task/worker".to_owned();
    let lease_secs = profile.plugins.config.m04_state_blackboard.default_lease_secs;
    let claimed = match base_ctx
        .blackboard
        .claim_intent(IntentClaim::new(
            lock_key.clone(),
            worker_id.clone(),
            lease_secs,
            Some("hybrid worker execution".to_owned()),
        ))
        .await
    {
        Ok(c) => c,
        Err(err) => {
            if let Some((provider, handle)) = provisioned {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
    };
    if claimed
        && let Err(err) = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                worker_id.clone(),
                worker.kind(),
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::ClaimIntent,
                    key: lock_key.clone(),
                    layer: BlackboardLayer::Working,
                    author: worker_id.clone(),
                },
            ))
            .await
    {
        let _ = base_ctx.blackboard.release_intent(&lock_key, &worker_id).await;
        if let Some((provider, handle)) = provisioned {
            let _ = provider.teardown(&handle).await;
        }
        return Err(err.into());
    }

    let w_task = make_agent_task(profile, "worker", prompt.to_owned(), Some("execute"), true);
    let w_res = worker.execute(w_task, &w_ctx).await;

    if claimed {
        let _ = base_ctx.blackboard.release_intent(&lock_key, &worker_id).await;
        let _ = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                worker_id.clone(),
                worker.kind(),
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::ReleaseIntent,
                    key: lock_key,
                    layer: BlackboardLayer::Working,
                    author: worker_id.clone(),
                },
            ))
            .await;
    }

    let mut w_out = match w_res {
        Ok(out) => out,
        Err(err) => {
            if let Some((provider, handle)) = provisioned {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
    };
    total_usage.accumulate(&w_out.usage);
    total_steps = total_steps.saturating_add(w_out.steps);

    if worker_is_external && w_out.verified
        && let Err(err) = run_m07_for_external(profile, &w_ctx, &mut w_out).await
    {
        if let Some((provider, handle)) = provisioned {
            let _ = provider.teardown(&handle).await;
        }
        return Err(err);
    }

    if !w_out.verified {
        finalize_external_sandbox(
            profile,
            &base_ctx.workspace_root,
            merge_queue,
            provisioned,
            &mut w_out,
        )
        .await?;
        w_out.steps = total_steps;
        w_out.usage = total_usage;
        w_out.head_event_id = base_ctx.session.head_event().await?;
        return Ok(w_out);
    }

    // Reviewer step: honor external ACP / GenericCli reviewer if configured; otherwise run native CleanCritic in live runs (when m08_clean_critic is enabled) or when a mock reviewer turn is present.
    let reviewer_is_external = profile
        .roles
        .get("reviewer")
        .is_some_and(|b| b.executor != ExecutorKindTag::Native);
    let mut provisioned = provisioned;
    if reviewer_is_external {
        let reviewer = match ensure_role_executor("reviewer") {
            Ok(exec) => exec,
            Err(err) => {
                if let Some((provider, handle)) = provisioned.take() {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err);
            }
        };
        enriching_session.set_current_role("reviewer");
        progress.emit_stage(
            "reviewer",
            &reviewer.kind(),
            effective_model_for_role(profile, "reviewer").as_deref(),
        );
        let anonymize = profile.plugins.config.m08_clean_critic.anonymize_author;
        let rev_prompt = build_external_review_prompt(
            prompt,
            &planner_summary,
            &w_out.final_output,
            anonymize,
        );
        let mut rev_task =
            make_agent_task(profile, "reviewer", rev_prompt, Some("review"), true);
        rev_task
            .metadata
            .insert("skip_stop_verify".to_owned(), json!(true));
        let rev_out = if provisioned.is_some() {
            let mut r_ctx = w_ctx.clone();
            r_ctx.agent_id = AgentId::from_string("reviewer");
            if let Err(err) = validate_external_sandbox_policy(
                profile,
                &base_ctx.workspace_root,
                &base_ctx.session,
                &r_ctx.agent_id,
                "reviewer",
                &reviewer.kind(),
            )
            .await
            {
                if let Some((provider, handle)) = provisioned.take() {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err);
            }
            match reviewer.execute(rev_task, &r_ctx).await {
                Ok(out) => out,
                Err(err) => {
                    if let Some((provider, handle)) = provisioned.take() {
                        let _ = provider.teardown(&handle).await;
                    }
                    return Err(err.into());
                }
            }
        } else {
            let mut r_ctx = base_ctx.clone();
            r_ctx.agent_id = AgentId::from_string("reviewer");
            execute_external_with_guards(
                profile,
                reviewer.as_ref(),
                rev_task,
                &r_ctx,
                merge_queue,
                false,
            )
            .await?
        };
        total_usage.accumulate(&rev_out.usage);
        total_steps = total_steps.saturating_add(rev_out.steps);
        let passed = external_reviewer_passed(&rev_out);
        if let Err(err) = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("reviewer"),
                reviewer.kind(),
                EventPayload::VerificationResult {
                    verifier: format!("external_reviewer:{}", reviewer.id()),
                    passed,
                    summary: format!(
                        "External reviewer ({}) completed: passed={passed}",
                        reviewer.kind()
                    ),
                    diagnostics: if passed {
                        Vec::new()
                    } else {
                        vec![rev_out.final_output.clone()]
                    },
                },
            ))
            .await
        {
            if let Some((provider, handle)) = provisioned.take() {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
        if !passed {
            w_out.verified = false;
            w_out.termination = if matches!(rev_out.termination, RunTermination::Completed) {
                RunTermination::Blocked {
                    reason: format!("External reviewer ({}) rejected submission", reviewer.id()),
                }
            } else {
                rev_out.termination
            };
        }
    } else {
        let run_reviewer =
            should_run_hybrid_native_reviewer(profile, role_executors, mock_script);
        if run_reviewer && let Ok(reviewer_llm) = build_llm_for_role(profile, "reviewer", mock_script) {
            progress.emit_stage(
                "reviewer",
                &ExecutorKind::Native,
                effective_model_for_role(profile, "reviewer").as_deref(),
            );
            let critic_cfg = CleanCriticConfig {
                verify_on_stop: false,
                ..build_m08_config(profile)
            };
            let panel = vec![CriticPanelMember {
                critic_id: "hybrid-reviewer".to_owned(),
                model: profile
                    .roles
                    .get("reviewer")
                    .and_then(|r| r.model.clone())
                    .unwrap_or_else(|| profile.model.default_model.clone()),
                provider: Arc::new(RubricNormalizingLlm::new(reviewer_llm)),
                reasoning_effort: profile
                    .roles
                    .get("reviewer")
                    .and_then(|r| r.reasoning_effort)
                    .or(profile.model.reasoning_effort)
                    .or(Some(qioqio_core::ReasoningEffort::High)),
            }];
            let critic = CleanCriticPlugin::new(critic_cfg, panel);
            let artifact = ReviewArtifact {
                candidate_key: "worker".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: w_out.final_output.clone(),
                evidence_excerpts: vec![planner_summary],
                author_id: Some("worker".to_owned()),
                author_model: None,
            };
            let report = match critic.review_single(&artifact, &w_ctx.work_dir).await {
                Ok(r) => r,
                Err(err) => {
                    if let Some((provider, handle)) = provisioned.take() {
                        let _ = provider.teardown(&handle).await;
                    }
                    return Err(err.into());
                }
            };
            let passed = report.majority_passed;
            if let Err(err) = base_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string("reviewer"),
                    ExecutorKind::Native,
                    EventPayload::VerificationResult {
                        verifier: "m08_clean_critic".to_owned(),
                        passed,
                        summary: format!(
                            "Hybrid clean_critic review: majority_passed={passed}"
                        ),
                        diagnostics: report
                            .minority_dissents
                            .iter()
                            .map(|d| d.rationale.clone())
                            .collect(),
                    },
                ))
                .await
            {
                if let Some((provider, handle)) = provisioned.take() {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err.into());
            }
            if !passed {
                w_out.verified = false;
                w_out.termination = RunTermination::Blocked {
                    reason: "CleanCritic rejected worker submission".to_owned(),
                };
            }
            total_steps = total_steps.saturating_add(1);
        }
    }

    finalize_external_sandbox(
        profile,
        &base_ctx.workspace_root,
        merge_queue,
        provisioned,
        &mut w_out,
    )
    .await?;

    w_out.steps = total_steps;
    w_out.usage = total_usage;
    w_out.head_event_id = base_ctx.session.head_event().await?;
    Ok(w_out)
}

fn should_run_hybrid_native_reviewer(
    profile: &ProfileConfig,
    role_executors: &BTreeMap<String, Arc<dyn AgentExecutor>>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> bool {
    match mock_script {
        Some(script) => script.has_unconsumed_role("reviewer"),
        None => {
            profile
                .plugins
                .effective_enabled()
                .iter()
                .any(|p| p == "m08_clean_critic")
                && role_executors.contains_key("reviewer")
        }
    }
}

fn build_external_review_prompt(
    task_prompt: &str,
    planner_summary: &str,
    worker_output: &str,
    anonymize_author: bool,
) -> String {
    let label = if anonymize_author {
        "Candidate Submission"
    } else {
        "Worker Submission"
    };
    if planner_summary.trim().is_empty() {
        format!("Review the following submission for task:\n{task_prompt}\n\n{label}:\n{worker_output}")
    } else {
        format!(
            "Review the following submission for task:\n{task_prompt}\n\nPlan Context:\n{planner_summary}\n\n{label}:\n{worker_output}"
        )
    }
}

fn external_reviewer_passed(outcome: &AgentRunOutcome) -> bool {
    if !outcome.verified {
        return false;
    }
    if let Ok(val) = serde_json::from_str::<Value>(outcome.final_output.trim()) {
        if val.get("passed").and_then(Value::as_bool) == Some(false) {
            return false;
        }
        if let Some(verdict) = val.get("verdict").and_then(Value::as_str)
            && matches!(
                verdict.trim().to_ascii_lowercase().as_str(),
                "fail" | "failed" | "reject" | "rejected" | "block" | "blocked"
            )
        {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_coordinated_group_debate(
    profile: &ProfileConfig,
    prompt: &str,
    _role_executors: &BTreeMap<String, Arc<dyn AgentExecutor>>,
    ensure_role_executor: &(dyn Fn(&str) -> Result<Arc<dyn AgentExecutor>> + Send + Sync),
    enriching_session: &Arc<EventEnrichingSession>,
    progress: &ProgressReporter,
    base_ctx: &ExecutionContext,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> Result<AgentRunOutcome> {
    let mut total_usage = TokenUsage::default();
    let mut total_steps = 0usize;

    let planner = ensure_role_executor("planner")?;
    enriching_session.set_current_role("planner");
    progress.emit_stage(
        "planner",
        &planner.kind(),
        effective_model_for_role(profile, "planner").as_deref(),
    );
    let mut p_ctx = base_ctx.clone();
    p_ctx.agent_id = AgentId::from_string("debater-planner");
    let p_task = make_agent_task(profile, "planner", prompt.to_owned(), Some("plan"), true);
    let p_out = planner.execute(p_task, &p_ctx).await?;
    total_usage.accumulate(&p_out.usage);
    total_steps = total_steps.saturating_add(p_out.steps);

    let worker = ensure_role_executor("worker")?;
    enriching_session.set_current_role("worker");
    progress.emit_stage(
        "worker",
        &worker.kind(),
        effective_model_for_role(profile, "worker").as_deref(),
    );
    let mut w_ctx = base_ctx.clone();
    w_ctx.agent_id = AgentId::from_string("debater-worker");
    let w_task = make_agent_task(profile, "worker", prompt.to_owned(), Some("execute"), true);
    let w_out = worker.execute(w_task, &w_ctx).await?;
    total_usage.accumulate(&w_out.usage);
    total_steps = total_steps.saturating_add(w_out.steps);

    let mut verified = p_out.verified && w_out.verified;
    let mut combined_output = format!(
        "Debater A:\n{}\n\nDebater B:\n{}",
        p_out.final_output, w_out.final_output
    );

    let has_reviewer = mock_script
        .map(|s| s.has_unconsumed_role("reviewer"))
        .unwrap_or(true);
    if has_reviewer && let Ok(reviewer_llm) = build_llm_for_role(profile, "reviewer", mock_script) {
        let critic_cfg = CleanCriticConfig {
            verify_on_stop: false,
            ..build_m08_config(profile)
        };
        let panel = vec![CriticPanelMember {
            critic_id: "debate-critic".to_owned(),
            model: profile
                .roles
                .get("reviewer")
                .and_then(|r| r.model.clone())
                .unwrap_or_else(|| profile.model.default_model.clone()),
            provider: Arc::new(RubricNormalizingLlm::new(reviewer_llm)),
            reasoning_effort: Some(qioqio_core::ReasoningEffort::High),
        }];
        let critic = CleanCriticPlugin::new(critic_cfg, panel);
        let artifacts = vec![
            ReviewArtifact {
                candidate_key: "planner".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: p_out.final_output.clone(),
                evidence_excerpts: Vec::new(),
                author_id: Some("debater-planner".to_owned()),
                author_model: None,
            },
            ReviewArtifact {
                candidate_key: "worker".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: w_out.final_output.clone(),
                evidence_excerpts: Vec::new(),
                author_id: Some("debater-worker".to_owned()),
                author_model: None,
            },
        ];
        // Note: if mock script has only 1 reviewer turn, review_single on the merged synthesis
        // keeps MockScript from exhausting on the 2nd candidate!
        let remaining_rev = mock_script
            .map(|s| s.has_unconsumed_role("reviewer"))
            .unwrap_or(false);
        let report = if remaining_rev && mock_script.is_some() {
            let merged = ReviewArtifact {
                candidate_key: "synthesized_debate".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: combined_output.clone(),
                evidence_excerpts: Vec::new(),
                author_id: Some("debate-participants".to_owned()),
                author_model: None,
            };
            critic.review_single(&merged, &base_ctx.work_dir).await?
        } else {
            critic.review_panel(&artifacts, &base_ctx.work_dir).await?
        };
        verified = verified && report.majority_passed;
        let dissents: Vec<String> = report
            .minority_dissents
            .iter()
            .map(|d| format!("{}: {}", d.critic_label, d.rationale))
            .collect();
        if !dissents.is_empty() {
            base_ctx
                .blackboard
                .write(BlackboardEntry::new(
                    "debate/minority_dissent",
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Finding,
                    json!(dissents),
                    AgentId::from_string("reviewer"),
                ))
                .await?;
            base_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string("reviewer"),
                    ExecutorKind::Native,
                    EventPayload::BlackboardMutation {
                        op: BlackboardOp::Write,
                        key: "debate/minority_dissent".to_owned(),
                        layer: BlackboardLayer::Working,
                        author: AgentId::from_string("reviewer"),
                    },
                ))
                .await?;
        }
        base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("reviewer"),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "m08_clean_critic".to_owned(),
                    passed: report.majority_passed,
                    summary: format!(
                        "GroupDebate review: majority_passed={}, dissents={}",
                        report.majority_passed,
                        report.minority_dissents.len()
                    ),
                    diagnostics: dissents.clone(),
                },
            ))
            .await?;
        combined_output = format!(
            "{combined_output}\n\nSynthesis:\n{}",
            report
                .candidate_scores
                .first()
                .map(|c| c.summary.as_str())
                .unwrap_or("completed")
        );
        total_steps = total_steps.saturating_add(1);
    }

    let head_event_id = base_ctx.session.head_event().await?;
    Ok(AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: AgentId::from_string("group-debate"),
        executor_kind: ExecutorKind::Native,
        final_output: combined_output,
        steps: total_steps,
        usage: total_usage,
        head_event_id,
        verified,
        termination: if verified {
            RunTermination::Completed
        } else {
            RunTermination::Blocked {
                reason: "GroupDebate verification failed".to_owned(),
            }
        },
    })
}

pub async fn exec_recommend(args: RecommendArgs) -> Result<Value> {
    let input = RecommendInput::new(&args.task);
    let rec = match args.mode {
        RecommendMode::Deterministic => TaskRecommender::recommend_deterministic(&input),
        RecommendMode::Llm => {
            let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
            let model_name = args.model_profile.as_deref().unwrap_or("claude");
            let profile =
                load_effective_profile(&profiles_dir, Some(model_name), None, &[], None)?;
            let classifier_model = profile
                .model
                .classifier_model
                .clone()
                .unwrap_or_else(|| profile.model.default_model.clone());
            let mock = match &args.mock_script {
                Some(path) => Some(ScriptedMockLlm::from_file(path)?),
                None => None,
            };
            let provider = build_llm_for_role(&profile, "classifier", mock.as_ref())?;
            TaskRecommender::recommend_with_llm(&input, provider, &classifier_model).await
        }
    };
    Ok(serde_json::to_value(rec)?)
}

fn event_payload_type_name(payload: &EventPayload) -> &'static str {
    match payload {
        EventPayload::UserInput { .. } => "user_input",
        EventPayload::SteeringInject { .. } => "steering_inject",
        EventPayload::ModelRequest { .. } => "model_request",
        EventPayload::ModelResponse { .. } => "model_response",
        EventPayload::ToolCall { .. } => "tool_call",
        EventPayload::ToolResult { .. } => "tool_result",
        EventPayload::HookDecision { .. } => "hook_decision",
        EventPayload::ExternalAgentOutput { .. } => "external_agent_output",
        EventPayload::BlackboardMutation { .. } => "blackboard_mutation",
        EventPayload::CompactionCheckpoint { .. } => "compaction_checkpoint",
        EventPayload::VerificationResult { .. } => "verification_result",
    }
}

pub(crate) fn compute_replay_stats(events: &[EventEnvelope]) -> Value {
    let mut event_type_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tool_calls: usize = 0;
    let mut tool_results: usize = 0;
    let mut tool_duration_ms_total: u64 = 0;
    let mut usage = TokenUsage::default();

    for ev in events {
        let type_name = event_payload_type_name(&ev.payload);
        *event_type_counts.entry(type_name.to_owned()).or_insert(0) += 1;

        match &ev.payload {
            EventPayload::ToolCall { .. } => {
                tool_calls = tool_calls.saturating_add(1);
            }
            EventPayload::ToolResult { duration_ms, .. } => {
                tool_results = tool_results.saturating_add(1);
                tool_duration_ms_total = tool_duration_ms_total.saturating_add(*duration_ms);
            }
            EventPayload::ModelResponse { usage: resp_usage, .. } => {
                usage.accumulate(resp_usage);
            }
            _ => {}
        }
    }

    let cache_hit_rate = if usage.input_tokens == 0 {
        0.0
    } else {
        usage.cached_tokens as f64 / usage.input_tokens as f64
    };

    json!({
        "total_events": events.len(),
        "event_type_counts": event_type_counts,
        "tool_calls": tool_calls,
        "tool_results": tool_results,
        "tool_duration_ms_total": tool_duration_ms_total,
        "usage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cached_tokens": usage.cached_tokens,
            "cache_creation_tokens": usage.cache_creation_tokens,
            "reasoning_tokens": usage.reasoning_tokens,
        },
        "cache_hit_rate": cache_hit_rate,
    })
}

pub fn format_replay_stats_text(val: &Value) -> String {
    let head = val
        .get("head")
        .and_then(Value::as_str)
        .unwrap_or("<none>");
    let stats = val.get("stats");
    let total_events = stats
        .and_then(|s| s.get("total_events"))
        .and_then(Value::as_u64)
        .or_else(|| val.get("count").and_then(Value::as_u64))
        .unwrap_or(0);
    let tool_calls = stats
        .and_then(|s| s.get("tool_calls"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let tool_results = stats
        .and_then(|s| s.get("tool_results"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let tool_duration_ms_total = stats
        .and_then(|s| s.get("tool_duration_ms_total"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let usage = stats.and_then(|s| s.get("usage"));
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = usage
        .and_then(|u| u.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation_tokens = usage
        .and_then(|u| u.get("cache_creation_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = usage
        .and_then(|u| u.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_hit_rate = stats
        .and_then(|s| s.get("cache_hit_rate"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let type_summary = stats
        .and_then(|s| s.get("event_type_counts"))
        .and_then(Value::as_object)
        .map(|map| {
            if map.is_empty() {
                "none".to_owned()
            } else {
                map.iter()
                    .map(|(k, v)| format!("{k}={}", v.as_u64().unwrap_or(0)))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        })
        .unwrap_or_else(|| "none".to_owned());

    format!(
        "Replay stats (head={head}):\n  total_events: {total_events}\n  event_types: {type_summary}\n  tools: calls={tool_calls}, results={tool_results}, duration_ms_total={tool_duration_ms_total}\n  tokens: input={input_tokens}, output={output_tokens}, cached={cached_tokens}, cache_creation={cache_creation_tokens}, reasoning={reasoning_tokens}\n  cache_hit_rate: {:.2}% ({cache_hit_rate:.4})",
        cache_hit_rate * 100.0
    )
}

pub async fn exec_replay(args: ReplayArgs) -> Result<Value> {
    if !args.log.is_file() {
        bail!("event log '{}' does not exist", args.log.display());
    }
    let log = JsonlTreeEventLog::open(&args.log)?;
    let all = log.all_events().await?;
    // Validate parent_id referential integrity across all records (fail closed on dangling parent_id)
    let id_set: BTreeSet<&str> = all.iter().map(|e| e.id.as_str()).collect();
    for ev in &all {
        if let Some(pid) = &ev.parent_id
            && !id_set.contains(pid.as_str())
        {
            bail!(
                "corrupt event log '{}': event '{}' references dangling parent_id '{}'",
                args.log.display(),
                ev.id,
                pid
            );
        }
    }

    let (head_used, events) = if let Some(head_str) = &args.head {
        let target = EventId::from_string(head_str.clone());
        let chain = log.lineage(&target).await?;
        (Some(head_str.clone()), chain)
    } else {
        let head = log.head().await?;
        let head_str = head.as_ref().map(|h| h.as_str().to_owned());
        let events = if args.stats
            && let Some(head_id) = head.as_ref()
        {
            log.lineage(head_id).await?
        } else {
            all
        };
        (head_str, events)
    };

    if args.stats {
        let stats = compute_replay_stats(&events);
        Ok(json!({
            "log": args.log.display().to_string(),
            "head": head_used,
            "count": events.len(),
            "events": events,
            "stats": stats,
        }))
    } else {
        Ok(json!({
            "log": args.log.display().to_string(),
            "head": head_used,
            "count": events.len(),
            "events": events,
        }))
    }
}

pub async fn exec_tree(args: TreeArgs) -> Result<Value> {
    if !args.log.is_file() {
        bail!("event log '{}' does not exist", args.log.display());
    }
    let log = JsonlTreeEventLog::open(&args.log)?;
    if let Some(target_str) = &args.rollback {
        let target = EventId::from_string(target_str.clone());
        if log.get(&target).await?.is_none() {
            bail!(
                "cannot rollback: event id '{target_str}' not found in '{}'",
                args.log.display()
            );
        }
        log.set_head(Some(target)).await?;
    }

    let head = log.head().await?.map(|h| h.as_str().to_owned());
    let all = log.all_events().await?;
    Ok(json!({
        "log": args.log.display().to_string(),
        "head": head,
        "total_events": all.len(),
    }))
}

pub async fn exec_agents(args: AgentsArgs) -> Result<Value> {
    let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
    let overrides = CliOverrides {
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ..CliOverrides::default()
    };
    let mut effective_overlays = discover_auto_config_overlays(Path::new("."));
    effective_overlays.extend(args.profile_overlays.iter().cloned());
    let has_overlays = !effective_overlays.is_empty();
    let mut profile = load_effective_profile(
        &profiles_dir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &effective_overlays,
        Some(&overrides),
    )?;
    apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        false,
        false,
        false,
        is_offline_env(),
    )?;

    let mut executors = Vec::new();
    if profile.roles.is_empty() {
        executors.push(json!({
            "role": profile.scenario.default_role,
            "id": format!("native-{}", profile.scenario.default_role),
            "kind": "native",
            "model": profile.model.default_model,
        }));
    } else {
        for (role_name, binding) in &profile.roles {
            let exec_kind = binding.to_executor_kind(&profile.acp_templates)?;
            let kind_str = match exec_kind {
                ExecutorKind::Native => "native",
                ExecutorKind::Acp { .. } => "acp",
                ExecutorKind::GenericCli { .. } => "generic_cli",
            };
            let resolved = binding.resolve_acp(&profile.acp_templates)?;
            executors.push(json!({
                "role": role_name,
                "id": format!("{kind_str}-{role_name}"),
                "kind": kind_str,
                "executor_kind": exec_kind,
                "model": binding.model.clone().unwrap_or_else(|| profile.model.default_model.clone()),
                "acp_command": resolved.acp_command,
                "acp_args": resolved.acp_args,
                "acp_permission_policy": (kind_str == "acp").then(|| resolved.effective_acp_permission_policy()),
                "mcp_injection_mode": (kind_str == "acp").then(|| resolved.effective_mcp_injection_mode()),
                "cli_command": binding.cli_command,
            }));
        }
    }

    let dummy_log: Arc<dyn EventLog> = Arc::new(qioqio_core::InMemoryEventLog::new());
    let dummy_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        dummy_log,
        profile.safety.budget.to_budget_limits(),
        Vec::new(),
    ));
    let (pm, tool_reg) = assemble_plugins_and_tools(
        &profile,
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        dummy_session,
        Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        None,
        None,
        Arc::new(ExecutorRegistry::new()),
        None,
        None,
        Vec::new(),
        Arc::new(qioqio_plugins::m10_safety_guard::FailClosedHitlApprover),
        true,
        true,
        None,
    )?;

    let plugins: Vec<Value> = pm
        .list()
        .into_iter()
        .filter(|m| m.id != "cli_runtime_policy")
        .map(|m| serde_json::to_value(m).unwrap_or_else(|_| json!({})))
        .collect();

    let tools: Vec<Value> = tool_reg
        .read()
        .map_err(|_| anyhow!("shared tool registry lock poisoned"))?
        .all_specs()
        .into_iter()
        .map(|s| {
            json!({
                "name": s.name,
                "read_only": s.read_only,
                "deferred": s.deferred,
                "tags": s.tags,
            })
        })
        .collect();

    Ok(json!({
        "profile_name": profile.profile_name,
        "scenario": profile.scenario,
        "sandbox": profile.sandbox,
        "executors": executors,
        "plugins": plugins,
        "tools": tools,
    }))
}

pub async fn exec_bb(args: BbArgs) -> Result<Value> {
    match args.op {
        BbSubcommand::Read(r) => {
            if r.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&r.backend)?;
            if !r.store.exists() {
                return Ok(json!({
                    "found": false,
                    "key": r.key,
                    "entry": Value::Null,
                }));
            }
            let store = open_blackboard_store(backend, &r.store)?;
            match store.read(&r.key).await? {
                Some(entry) => Ok(json!({
                    "found": true,
                    "entry": entry,
                })),
                None => Ok(json!({
                    "found": false,
                    "key": r.key,
                    "entry": Value::Null,
                })),
            }
        }
        BbSubcommand::Write(w) => {
            if w.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&w.backend)?;
            let layer = parse_bb_layer(&w.layer)?;
            let kind = parse_bb_kind(&w.kind)?;
            let parsed_value = serde_json::from_str::<Value>(&w.value)
                .unwrap_or_else(|_| Value::String(w.value.clone()));
            let store = open_blackboard_store(backend, &w.store)?;
            let entry = BlackboardEntry::new(
                w.key.clone(),
                layer,
                kind,
                parsed_value,
                AgentId::from_string(w.author.clone()),
            );
            let version = store.write(entry).await?;
            Ok(json!({
                "key": w.key,
                "layer": layer,
                "kind": kind,
                "author": w.author,
                "version": version,
            }))
        }
        BbSubcommand::Claim(c) => {
            if c.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&c.backend)?;
            let store = open_blackboard_store(backend, &c.store)?;
            let claimed = store
                .claim_intent(IntentClaim::new(
                    c.key.clone(),
                    AgentId::from_string(c.owner.clone()),
                    c.lease_secs,
                    c.note,
                ))
                .await?;
            Ok(json!({
                "claimed": claimed,
                "key": c.key,
                "owner": c.owner,
                "lease_secs": c.lease_secs,
            }))
        }
        BbSubcommand::Release(r) => {
            if r.key.trim().is_empty() {
                bail!("--key must not be empty");
            }
            let backend = parse_backend_alias(&r.backend)?;
            let store = open_blackboard_store(backend, &r.store)?;
            let released = store
                .release_intent(&r.key, &AgentId::from_string(r.owner.clone()))
                .await?;
            Ok(json!({
                "released": released,
                "key": r.key,
                "owner": r.owner,
            }))
        }
        BbSubcommand::List(l) => {
            let backend = parse_backend_alias(&l.backend)?;
            if !l.store.exists() {
                return Ok(json!({ "entries": [] }));
            }
            let layer = l.layer.as_deref().map(parse_bb_layer).transpose()?;
            let kind = l.kind.as_deref().map(parse_bb_kind).transpose()?;
            let store = open_blackboard_store(backend, &l.store)?;
            let entries = store
                .list(BlackboardQuery {
                    layer,
                    kind,
                    prefix: l.prefix,
                    top_k: l.top_k,
                })
                .await?;
            Ok(json!({ "entries": entries }))
        }
    }
}

pub async fn exec_bb_mcp(args: BbMcpArgs) -> Result<()> {
    let backend = match args.backend.as_deref() {
        Some(b) => parse_backend_alias(b)?,
        None => infer_backend_from_path(&args.blackboard),
    };
    let store = open_blackboard_store(backend, &args.blackboard)?;
    let server = BlackboardMcpServer::new(store, AgentId::from_string(args.agent_id))
        .with_default_lease_secs(args.default_lease_secs);
    server.serve_stdio(CancellationToken::new()).await?;
    Ok(())
}

async fn ensure_eval_git_repo(work_dir: &Path) -> Result<()> {
    if work_dir.join(".git").exists() {
        return Ok(());
    }
    let gitignore_path = work_dir.join(".gitignore");
    let existing = std::fs::read_to_string(&gitignore_path).unwrap_or_default();
    if !existing.lines().any(|l| l.trim() == ".qioqio/") {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(".qioqio/\n");
        std::fs::write(&gitignore_path, updated)?;
    }

    async fn run_git_cmd(dir: &Path, args: &[&str]) -> Result<()> {
        let out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .await
            .with_context(|| format!("spawn git {}", args.join(" ")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("git {} failed: {stderr}", args.join(" "));
        }
        Ok(())
    }

    run_git_cmd(work_dir, &["init", "-b", "main"]).await?;
    run_git_cmd(work_dir, &["config", "user.name", "qioqio"]).await?;
    run_git_cmd(work_dir, &["config", "user.email", "qioqio@localhost"]).await?;
    run_git_cmd(work_dir, &["add", "-A"]).await?;
    run_git_cmd(
        work_dir,
        &[
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "init eval trial",
        ],
    )
    .await?;
    Ok(())
}

struct CliTrialExecutor {
    profiles_dir: Option<PathBuf>,
    progress: Arc<ProgressReporter>,
}

#[async_trait]
impl EvalTrialExecutor for CliTrialExecutor {
    async fn run_trial(&self, req: EvalTrialRequest) -> qioqio_evals::EvalResult<EvalTrialOutcome> {
        let started = Instant::now();
        let latency_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let task_id = req.task_id.clone();
        let repeat_index = req.repeat_index;
        let disable_scaffolds = req.disable_scaffolds;

        let profiles_dir = resolve_profiles_dir(self.profiles_dir.as_deref());
        let overlays: Vec<PathBuf> = req.profile_overlay.iter().cloned().collect();
        let overrides = CliOverrides {
            disable_scaffolds: req.disable_scaffolds.then_some(true),
            ..CliOverrides::default()
        };
        if let Ok(resolved_profile) = load_effective_profile(
            &profiles_dir,
            req.model_profile.as_deref(),
            Some(&req.profile),
            &overlays,
            Some(&overrides),
        ) && resolved_profile.sandbox.kind == SandboxKind::GitWorktree
            && let Err(err) = ensure_eval_git_repo(&req.work_dir).await
        {
            let out = EvalTrialOutcome {
                verified: false,
                total_tokens: 0,
                latency_ms: latency_ms(),
                termination_kind: "error".to_owned(),
                error: Some(err.to_string()),
            };
            self.progress
                .emit_eval_trial(&task_id, repeat_index, disable_scaffolds, &out);
            return Ok(out);
        }

        let run_args = RunArgs {
            profile: req.profile,
            model_profile: req.model_profile,
            profile_overlays: overlays,
            profiles_dir: self.profiles_dir.clone(),
            prompt: req.prompt,
            steering: Vec::new(),
            follow_ups: Vec::new(),
            workdir: req.work_dir,
            mock_script: req.mock_script,
            disable_scaffolds: req.disable_scaffolds,
            session_dir: Some(req.session_dir),
            model: None,
            provider: None,
            sandbox: None,
            topology: None,
            max_steps: None,
            max_tokens: None,
            max_wall_secs: None,
            set_overrides: Vec::new(),
            unset_overrides: Vec::new(),
            json: true,
            progress: false,
            no_progress: true,
        };

        let trial_outcome = match exec_run(run_args).await {
            Ok(outcome) => {
                let termination_kind = serde_json::to_value(&outcome.termination)
                    .ok()
                    .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned());
                EvalTrialOutcome {
                    verified: outcome.verified,
                    total_tokens: outcome.usage.total_tokens(),
                    latency_ms: latency_ms(),
                    termination_kind,
                    error: None,
                }
            }
            Err(err) => EvalTrialOutcome {
                verified: false,
                total_tokens: 0,
                latency_ms: latency_ms(),
                termination_kind: "error".to_owned(),
                error: Some(err.to_string()),
            },
        };
        self.progress.emit_eval_trial(
            &task_id,
            repeat_index,
            disable_scaffolds,
            &trial_outcome,
        );
        Ok(trial_outcome)
    }
}

pub async fn exec_eval(args: EvalArgs) -> Result<(Value, String)> {
    let progress = Arc::new(ProgressReporter::new_stderr(args.effective_progress(), 0));
    let suite = EvalSuiteManifest::from_file(&args.suite)?;
    let runner = EvalRunner::new(Arc::new(CliTrialExecutor {
        profiles_dir: args.profiles_dir.clone(),
        progress: Arc::clone(&progress),
    }));
    let report = runner
        .run_suite(
            &suite,
            EvalRunOptions {
                disable_scaffolds: args.disable_scaffolds,
                compare_deletion: args.compare_deletion,
            },
        )
        .await?;

    progress.emit_eval_summary(
        &report.suite_name,
        report.pass_at_1,
        report.pass_k,
        report.total_tokens,
    );

    if let Some(out_path) = &args.out {
        match args.effective_output_format() {
            EvalOutputFormat::Json => report.write_json(out_path)?,
            EvalOutputFormat::Markdown => report.write_markdown(out_path)?,
        }
    }

    let md = report.to_markdown();
    let json_val = serde_json::to_value(&report)?;
    Ok((json_val, md))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static WIRING_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            let seq = WIRING_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "qioqio_wiring_test_{prefix}_{}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn acp_policy_guard_for_execution_scopes_git_worktree_outside_workspace_root() {
        let tmp = TestTempDir::new("wt_scope");
        let ws = tmp.path().join("repo");
        let wt = tmp.path().join("external_wt/wt1");
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(wt.join("reports")).unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(wt.join("src/main.rs"), "fn main() {}\n").unwrap();

        let canon_ws = std::fs::canonicalize(&ws).unwrap();
        let canon_wt = std::fs::canonicalize(&wt).unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::GitWorktree;
        profile.sandbox.writable_paths = vec!["reports".to_owned()];

        let handle = SandboxHandle {
            id: "wt1".to_owned(),
            kind: SandboxKind::GitWorktree,
            workspace_root: canon_ws.clone(),
            work_dir: canon_wt.clone(),
            branch: Some("qioqio/wt1".to_owned()),
            container_id: None,
            writable_paths: vec![canon_wt.join("reports")],
            denied_paths: Vec::new(),
            network_allowed: false,
            metadata: BTreeMap::new(),
        };

        let guard =
            AcpPolicyGuard::for_execution(&profile, &canon_ws, &canon_wt, Some(&handle)).unwrap();

        // 1. Absolute path inside worktree reports/ -> Approved
        let ok_wt_report = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c1".to_owned(),
            title: "write_file".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![canon_wt.join("reports/out.txt")],
            raw_input: Some(json!({"path": canon_wt.join("reports/out.txt")})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_wt_report),
            AcpPermissionDecision::Approve { .. }
        ));

        // 2. Absolute path targeting base repo reports/ -> Denied
        let bad_ws_report = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c2".to_owned(),
            title: "write_file".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![canon_ws.join("reports/out.txt")],
            raw_input: Some(json!({"path": canon_ws.join("reports/out.txt")})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&bad_ws_report),
            AcpPermissionDecision::Deny { .. }
        ));

        // 3. Absolute path targeting base repo src/main.rs -> Denied
        let bad_ws_src = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c3".to_owned(),
            title: "read_file".to_owned(),
            tool_name: Some("read_file".to_owned()),
            tool_kind: Some("read".to_owned()),
            locations: vec![canon_ws.join("src/main.rs")],
            raw_input: Some(json!({"path": canon_ws.join("src/main.rs")})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&bad_ws_src),
            AcpPermissionDecision::Deny { .. }
        ));
    }

    #[test]
    fn acp_policy_guard_patch_header_only_strips_a_or_b_under_subpath_writable() {
        let tmp = TestTempDir::new("patch_subpath");
        std::fs::create_dir_all(tmp.path().join("reports")).unwrap();
        std::fs::write(tmp.path().join("reports/ok.txt"), "before\n").unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec!["reports".to_owned()];

        let guard = AcpPolicyGuard::from_profile(&profile, tmp.path()).unwrap();

        // 1. Plain reports/ok.txt must NOT be stripped to ok.txt -> Approved
        let ok_plain = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "p1".to_owned(),
            title: "apply patch".to_owned(),
            tool_name: Some("patch".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"patch": "--- reports/ok.txt\n+++ reports/ok.txt\n"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_plain),
            AcpPermissionDecision::Approve { .. }
        ));

        // 2. a/ and b/ prefixes strip cleanly to reports/ok.txt -> Approved
        let ok_ab = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "p2".to_owned(),
            title: "apply patch".to_owned(),
            tool_name: Some("patch".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"patch": "--- a/reports/ok.txt\n+++ b/reports/ok.txt\n"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_ab),
            AcpPermissionDecision::Approve { .. }
        ));

        // 3. ../outside.txt and /tmp/pwned.txt must NOT strip first segment -> Denied
        for bad_patch in [
            "--- ../outside.txt\n+++ ../outside.txt\n",
            "--- /tmp/pwned.txt\n+++ /tmp/pwned.txt\n",
            "*** Update File: ../outside.txt\n",
        ] {
            let bad_req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "p_bad".to_owned(),
                title: "apply patch".to_owned(),
                tool_name: Some("patch".to_owned()),
                tool_kind: Some("edit".to_owned()),
                locations: Vec::new(),
                raw_input: Some(json!({"patch": bad_patch})),
                options: Vec::new(),
            };
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&bad_req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "must deny bad patch: {bad_patch}"
            );
        }
    }

    #[test]
    fn acp_policy_guard_blocks_file_uris_across_title_locations_url_and_custom_keys() {
        let tmp = TestTempDir::new("file_uris");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        let canon_ws = std::fs::canonicalize(&ws).unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec![".".to_owned()];
        profile.safety.allowed_domains = vec!["target.local".to_owned()];

        let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

        let bad_cases = [
            ("read_file file:///etc/passwd", "read_file", "read", vec![], json!({})),
            (
                "read_file",
                "read_file",
                "read",
                vec![PathBuf::from("file:///etc/passwd")],
                json!({}),
            ),
            (
                "read_file",
                "read_file",
                "read",
                vec![PathBuf::from("file://localhost/etc/passwd")],
                json!({}),
            ),
            (
                "read_file",
                "read_file",
                "read",
                vec![PathBuf::from("file://evil.com/etc/passwd")],
                json!({}),
            ),
            (
                "read_file",
                "read_file",
                "read",
                vec![PathBuf::from("https://target.local/api")],
                json!({}),
            ),
            (
                "read_file src/lib.rs",
                "read_file",
                "read",
                vec![PathBuf::from("src/lib.rs")],
                json!({"path": "src/lib.rs", "url": "file:///etc/passwd"}),
            ),
            (
                "read_file src/lib.rs",
                "read_file",
                "read",
                vec![PathBuf::from("src/lib.rs")],
                json!({"path": "src/lib.rs", "customTarget": "file:///etc/passwd"}),
            ),
            (
                "write_file",
                "write_file",
                "edit",
                vec![PathBuf::from("file:///tmp/pwned.txt")],
                json!({}),
            ),
        ];

        for (title, name, kind, locations, raw) in bad_cases {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: title.to_owned(),
                tool_name: Some(name.to_owned()),
                tool_kind: Some(kind.to_owned()),
                locations: locations.clone(),
                raw_input: Some(raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
                "safe_only must deny {title} {locations:?} {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {title} {locations:?} {raw}"
            );
        }

        // Positive controls
        let ok_file_uri = format!("file://{}/reports/ok.txt", canon_ws.display());
        let ok_write = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok1".to_owned(),
            title: "write_file reports/ok.txt".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![PathBuf::from(&ok_file_uri)],
            raw_input: Some(json!({"path": ok_file_uri})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_write),
            AcpPermissionDecision::Approve { .. }
        ));

        let ok_curl = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok2".to_owned(),
            title: "bash".to_owned(),
            tool_name: Some("bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"command": "curl https://target.local/api"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_curl),
            AcpPermissionDecision::Approve { .. }
        ));
    }

    #[test]
    fn acp_policy_guard_blocks_expanded_command_keys_and_reconstructs_program_args() {
        let tmp = TestTempDir::new("cmd_keys");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join(".env"), "SECRET=1\n").unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec![".".to_owned()];

        let guard = AcpPolicyGuard::from_profile(&profile, &ws).unwrap();

        for bad_raw in [
            json!({"path": "src/lib.rs", "commandLine": "cat .env"}),
            json!({"path": "src/lib.rs", "commandLine": "printenv"}),
            json!({"path": "src/lib.rs", "program": "bash", "arguments": ["-c", "id"]}),
            json!({"path": "src/lib.rs", "args": ["--file=.env"]}),
            json!({"executable": "export", "args": ["-p"]}),
        ] {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: "read_file src/lib.rs".to_owned(),
                tool_name: Some("read_file".to_owned()),
                tool_kind: Some("read".to_owned()),
                locations: vec![PathBuf::from("src/lib.rs")],
                raw_input: Some(bad_raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
                "safe_only must deny {bad_raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {bad_raw}"
            );
        }

        // Split rm -rf must hit high_risk_regexes in evaluate_blackboard_and_workspace even with writable_paths=["."]
        let split_rm = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "rm".to_owned(),
            title: "exec".to_owned(),
            tool_name: Some("bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"program": "rm", "arguments": ["-rf", "src"]})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&split_rm),
            AcpPermissionDecision::Deny { .. }
        ));

        // Positive controls: execute cargo --version and bb_write benign prose
        let ok_exec = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_exec".to_owned(),
            title: "exec".to_owned(),
            tool_name: Some("bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"program": "cargo", "arguments": ["--version"]})),
            options: Vec::new(),
        };
        let ok_exec_dec = guard.evaluate_blackboard_and_workspace(&ok_exec);
        assert!(
            matches!(ok_exec_dec, AcpPermissionDecision::Approve { .. }),
            "expected Approve for ok_exec, got {ok_exec_dec:?}"
        );

        let ok_bb = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_bb".to_owned(),
            title: "bb_write finding".to_owned(),
            tool_name: Some("bb_write".to_owned()),
            tool_kind: None,
            locations: Vec::new(),
            raw_input: Some(json!({
                "key": "finding/1",
                "value": {"file": "src/auth.rs", "note": "exposed .env"}
            })),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_bb),
            AcpPermissionDecision::Approve { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn acp_policy_guard_blocks_target_file_and_unmapped_relative_symlinks() {
        let tmp = TestTempDir::new("rel_symlinks");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        std::fs::write(tmp.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
        std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../outside_secret.txt",
            ws.join("sub/sym_tricky_dangling"),
        )
        .unwrap();
        std::os::unix::fs::symlink("/etc/passwd", ws.join("sym_single")).unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec!["reports".to_owned()];

        let guard = AcpPolicyGuard::from_profile(&profile, &ws).unwrap();

        for (kind, name, title, locs, raw) in [
            (
                "read",
                "read_file",
                "read_file src/lib.rs",
                vec![PathBuf::from("src/lib.rs")],
                json!({"target_file": "dir_link_to_etc/passwd"}),
            ),
            (
                "read",
                "read_file",
                "read_file src/lib.rs",
                vec![PathBuf::from("src/lib.rs")],
                json!({"target_file": "sub/sym_tricky_dangling"}),
            ),
            (
                "read",
                "read_file",
                "read_file src/lib.rs",
                vec![PathBuf::from("src/lib.rs")],
                json!({"customField": "dir_link_to_etc/passwd"}),
            ),
            (
                "read",
                "read_file",
                "read_file src/lib.rs",
                vec![PathBuf::from("src/lib.rs")],
                json!({"customField": "sym_single"}),
            ),
            (
                "edit",
                "write_file",
                "write_file reports/ok.txt",
                vec![PathBuf::from("reports/ok.txt")],
                json!({"target_file": "dir_link_to_etc/cron.d/pwn"}),
            ),
        ] {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: title.to_owned(),
                tool_name: Some(name.to_owned()),
                tool_kind: Some(kind.to_owned()),
                locations: locs,
                raw_input: Some(raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny symlink payload {raw}"
            );
        }

        // Positive control: write to reports/ok.txt with a non-symlink relative path in an Other field
        let ok_write = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok".to_owned(),
            title: "write_file reports/ok.txt".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![PathBuf::from("reports/ok.txt")],
            raw_input: Some(json!({"path": "reports/ok.txt", "relatedHint": "src/lib.rs"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_write),
            AcpPermissionDecision::Approve { .. }
        ));
    }

    #[tokio::test]
    async fn acp_policy_guard_it4_closes_uri_eq_cooccurring_cmd_prefix_file_and_code_key() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use qioqio_plugins::m10_safety_guard::{
            ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
        };

        struct CountingHitl(Arc<AtomicUsize>);

        #[async_trait::async_trait]
        impl HitlApprover for CountingHitl {
            async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ApprovalResponse {
                    approved: true,
                    note: Some("y".to_owned()),
                })
            }

            async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
                Ok(AskUserResponse {
                    answered: true,
                    answer: "ok".to_owned(),
                })
            }
        }

        let tmp = TestTempDir::new("it4_hardening");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(tmp.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
        }
        let canon_ws = std::fs::canonicalize(&ws).unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec![".".to_owned()];
        profile.safety.allowed_domains = vec!["target.local".to_owned()];

        let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

        let mut cmd_strings = Vec::new();
        AcpPolicyGuard::collect_command_strings(
            &json!({"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}),
            0,
            &mut cmd_strings,
        );
        assert!(
            cmd_strings.iter().any(|s| s == "nc 127.1 80"),
            "collect_command_strings must emit 'nc 127.1 80', got {cmd_strings:?}"
        );
        let mut rm_strings = Vec::new();
        AcpPolicyGuard::collect_command_strings(
            &json!({"command": "echo ok", "program": "rm", "arguments": ["-rf", "src"]}),
            0,
            &mut rm_strings,
        );
        assert!(rm_strings.iter().any(|s| s == "rm -rf src"));
        let mut exp_strings = Vec::new();
        AcpPolicyGuard::collect_command_strings(
            &json!({"command": "echo ok", "program": "export", "arguments": ["-p"]}),
            0,
            &mut exp_strings,
        );
        assert!(exp_strings.iter().any(|s| s == "export -p"));

        let hitl_calls = Arc::new(AtomicUsize::new(0));
        let hitl: Arc<dyn HitlApprover> = Arc::new(CountingHitl(Arc::clone(&hitl_calls)));
        let sid = SessionId::from_string("s-it4-unit");

        let all_three_bad = [
            ("read_file file:///etc/passwd?a=b", "read_file", "read", vec![], json!({})),
            ("read_file file:///etc/passwd#x=y", "read_file", "read", vec![], json!({})),
            (
                "read_file src/lib.rs",
                "read_file",
                "read",
                vec![PathBuf::from("src/lib.rs")],
                json!({"customTarget": "中文file:///etc/passwd"}),
            ),
            (
                "read_file src/lib.rs",
                "read_file",
                "read",
                vec![PathBuf::from("src/lib.rs")],
                json!({"customTarget": "path:file:///etc/passwd"}),
            ),
            (
                "read_file src/lib.rs",
                "read_file",
                "read",
                vec![PathBuf::from("src/lib.rs")],
                json!({"path": "src/lib.rs", "custom": "cat file:/etc/passwd"}),
            ),
            (
                "read_file src/lib.rs",
                "read_file",
                "read",
                vec![PathBuf::from("src/lib.rs")],
                json!({"path": "src/lib.rs", "url": "cat file:/etc/passwd"}),
            ),
        ];

        for (title, name, kind, locs, raw) in all_three_bad {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: title.to_owned(),
                tool_name: Some(name.to_owned()),
                tool_kind: Some(kind.to_owned()),
                locations: locs,
                raw_input: Some(raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
                "safe_only must deny {title} / {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {title} / {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl must hard-deny {title} / {raw}"
            );
        }

        let exec_and_code_bad = [
            ("bash", "bash", "execute", json!({"command": "cat file:///etc/passwd?a=b"})),
            ("bash", "bash", "execute", json!({"command": "cat --file=file:///etc/passwd?a=b"})),
            (
                "bash",
                "bash",
                "execute",
                json!({"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}),
            ),
            (
                "bash",
                "bash",
                "execute",
                json!({"command": "echo ok", "program": "rm", "arguments": ["-rf", "src"]}),
            ),
            (
                "bash",
                "bash",
                "execute",
                json!({"command": "echo ok", "program": "export", "arguments": ["-p"]}),
            ),
            (
                "cargo test",
                "cargo",
                "execute",
                json!({"commandLine": "cargo --manifest-path=@file:///etc/passwd"}),
            ),
            (
                "cargo test",
                "cargo",
                "execute",
                json!({"program": "cargo", "args": ["test", "--manifest-path", "@file:///etc/passwd"]}),
            ),
            ("code_mode", "code_mode", "other", json!({"code": "printenv"})),
            ("code_mode", "code_mode", "other", json!({"code": "cat .env"})),
            (
                "code_mode",
                "code_mode",
                "other",
                json!({"code": "write_file('../outside_secret.txt', 'pwn')"}),
            ),
            (
                "code_mode",
                "code_mode",
                "other",
                json!({"code": "write_file('file:///etc/passwd', 'pwn')"}),
            ),
        ];

        for (title, name, kind, raw) in exec_and_code_bad {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: title.to_owned(),
                tool_name: Some(name.to_owned()),
                tool_kind: Some(kind.to_owned()),
                locations: Vec::new(),
                raw_input: Some(raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl must hard-deny {raw}"
            );
        }

        assert_eq!(
            hitl_calls.load(Ordering::SeqCst),
            0,
            "hard-blocked requests must not invoke HitlApprover"
        );

        // Positive controls
        let ok_read_url = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok1".to_owned(),
            title: "read_file src/lib.rs".to_owned(),
            tool_name: Some("read_file".to_owned()),
            tool_kind: Some("read".to_owned()),
            locations: vec![PathBuf::from("src/lib.rs")],
            raw_input: Some(json!({"path": "src/lib.rs", "url": "https://target.local/api"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_safe_only(&ok_read_url),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_read_url),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_delegate_hitl(ok_read_url, "worker", &sid, &hitl).await,
            AcpPermissionDecision::Approve { .. }
        ));
        assert_eq!(hitl_calls.load(Ordering::SeqCst), 0);

        let ok_curl = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok2".to_owned(),
            title: "bash".to_owned(),
            tool_name: Some("bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"command": "curl https://target.local/api?a=b"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_curl),
            AcpPermissionDecision::Approve { .. }
        ));

        let ok_bb_code = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok3".to_owned(),
            title: "bb_write finding".to_owned(),
            tool_name: Some("bb_write".to_owned()),
            tool_kind: None,
            locations: Vec::new(),
            raw_input: Some(json!({
                "key": "finding/code",
                "value": {"file": "src/lib.rs", "code": "let x = 1; // .env", "note": "exposed .env"}
            })),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_bb_code),
            AcpPermissionDecision::Approve { .. }
        ));

        let ok_write_legit = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok4".to_owned(),
            title: "write_file reports/legit.txt".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![PathBuf::from("reports/legit.txt")],
            raw_input: Some(json!({"path": "reports/legit.txt"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_delegate_hitl(ok_write_legit, "worker", &sid, &hitl).await,
            AcpPermissionDecision::Approve { .. }
        ));
        assert_eq!(hitl_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn acp_policy_guard_it5_closes_alt_cmd_args_nested_obj_and_https_embedded_file_uri() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use qioqio_plugins::m10_safety_guard::{
            ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
        };

        struct CountingHitl(Arc<AtomicUsize>);

        #[async_trait::async_trait]
        impl HitlApprover for CountingHitl {
            async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ApprovalResponse {
                    approved: true,
                    note: Some("y".to_owned()),
                })
            }

            async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
                Ok(AskUserResponse {
                    answered: true,
                    answer: "ok".to_owned(),
                })
            }
        }

        let tmp = TestTempDir::new("it5_hardening");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        let canon_ws = std::fs::canonicalize(&ws).unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec![".".to_owned()];
        profile.safety.allowed_domains = vec!["target.local".to_owned()];
        profile.safety.allowed_cidrs.clear();

        let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

        // 1. Direct AcpPolicyGuard::collect_command_strings checks
        for key in ["commandLine", "exec", "shellCommand", "runCommand"] {
            let mut cmd_strings = Vec::new();
            AcpPolicyGuard::collect_command_strings(
                &json!({"command": "echo ok", key: "nc", "arguments": ["127.1", "80"]}),
                0,
                &mut cmd_strings,
            );
            assert!(
                cmd_strings.iter().any(|s| s == "nc 127.1 80"),
                "collect_command_strings must emit 'nc 127.1 80' for {key}, got {cmd_strings:?}"
            );
        }
        for payload in [
            json!({"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}}),
            json!({"exec": {"program": "nc", "arguments": ["127.1", "80"]}}),
        ] {
            let mut cmd_strings = Vec::new();
            AcpPolicyGuard::collect_command_strings(&payload, 0, &mut cmd_strings);
            assert!(
                cmd_strings.iter().any(|s| s == "nc 127.1 80"),
                "collect_command_strings must emit 'nc 127.1 80' for {payload}, got {cmd_strings:?}"
            );
        }
        let mut exp_strings = Vec::new();
        AcpPolicyGuard::collect_command_strings(
            &json!({"command": "echo ok", "commandLine": "export", "arguments": ["-p"]}),
            0,
            &mut exp_strings,
        );
        assert!(
            exp_strings.iter().any(|s| s == "export -p"),
            "collect_command_strings must emit 'export -p', got {exp_strings:?}"
        );

        let hitl_calls = Arc::new(AtomicUsize::new(0));
        let hitl: Arc<dyn HitlApprover> = Arc::new(CountingHitl(Arc::clone(&hitl_calls)));
        let sid = SessionId::from_string("s-it5-unit");

        // 2. All 3 policies hard-deny HTTPS-prefixed embedded file:// URIs in read_file
        for (field, val) in [
            ("custom", "https://target.local/ foo file:///etc/passwd"),
            ("url", "https://target.local/ foo file:///etc/passwd"),
            ("custom", "https://target.local/?u=file:///etc/passwd"),
            ("url", "https://target.local/?u=file:///etc/passwd"),
        ] {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: "read_file src/lib.rs".to_owned(),
                tool_name: Some("read_file".to_owned()),
                tool_kind: Some("read".to_owned()),
                locations: vec![PathBuf::from("src/lib.rs")],
                raw_input: Some(json!({"path": "src/lib.rs", field: val})),
                options: Vec::new(),
            };
            assert!(
                matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
                "safe_only must deny {field}={val}"
            );
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {field}={val}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl must hard-deny {field}={val}"
            );
        }

        // 3. evaluate_blackboard_and_workspace and evaluate_delegate_hitl hard-deny alt cmd / nested / bb smuggling
        let exec_and_bb_bad = [
            ("bash", "bash", "execute", json!({"command": "echo ok", "commandLine": "nc", "arguments": ["127.1", "80"]})),
            ("bash", "bash", "execute", json!({"command": "echo ok", "exec": "nc", "arguments": ["127.1", "80"]})),
            ("bash", "bash", "execute", json!({"command": "echo ok", "shellCommand": "nc", "arguments": ["127.1", "80"]})),
            ("bash", "bash", "execute", json!({"command": "echo ok", "runCommand": "nc", "arguments": ["127.1", "80"]})),
            ("bash", "bash", "execute", json!({"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}})),
            ("bash", "bash", "execute", json!({"command": "echo ok", "exec": "rm", "arguments": ["-rf", "src"]})),
            ("bash", "bash", "execute", json!({"command": "echo ok", "commandLine": "export", "arguments": ["-p"]})),
            ("bash", "bash", "execute", json!({"command": "echo https://target.local/?u=file:///etc/passwd"})),
            ("bb_write", "bb_write", "other", json!({"key": "f_bad", "value": {"nested": {"program": "nc", "arguments": ["127.1", "80"]}}})),
        ];

        for (title, name, kind, raw) in exec_and_bb_bad {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: title.to_owned(),
                tool_name: Some(name.to_owned()),
                tool_kind: Some(kind.to_owned()),
                locations: Vec::new(),
                raw_input: Some(raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl must hard-deny {raw}"
            );
        }

        assert_eq!(
            hitl_calls.load(Ordering::SeqCst),
            0,
            "hard-blocked requests must not invoke HitlApprover"
        );

        // 4. Positive controls
        for url in [
            "https://target.local/api?a=b",
            "https://target.local/profile:/v1",
        ] {
            let ok_read = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "ok_read".to_owned(),
                title: "read_file src/lib.rs".to_owned(),
                tool_name: Some("read_file".to_owned()),
                tool_kind: Some("read".to_owned()),
                locations: vec![PathBuf::from("src/lib.rs")],
                raw_input: Some(json!({"path": "src/lib.rs", "url": url})),
                options: Vec::new(),
            };
            assert!(matches!(
                guard.evaluate_safe_only(&ok_read),
                AcpPermissionDecision::Approve { .. }
            ));
            assert!(matches!(
                guard.evaluate_blackboard_and_workspace(&ok_read),
                AcpPermissionDecision::Approve { .. }
            ));
            assert!(matches!(
                guard.evaluate_delegate_hitl(ok_read, "worker", &sid, &hitl).await,
                AcpPermissionDecision::Approve { .. }
            ));
        }
        assert_eq!(hitl_calls.load(Ordering::SeqCst), 0);

        for raw in [
            json!({"command": "curl https://target.local/api?a=b"}),
            json!({"command": "echo ok", "commandLine": "cargo", "arguments": ["--version"]}),
        ] {
            let ok_bash = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "ok_bash".to_owned(),
                title: "bash".to_owned(),
                tool_name: Some("bash".to_owned()),
                tool_kind: Some("execute".to_owned()),
                locations: Vec::new(),
                raw_input: Some(raw),
                options: Vec::new(),
            };
            assert!(matches!(
                guard.evaluate_blackboard_and_workspace(&ok_bash),
                AcpPermissionDecision::Approve { .. }
            ));
        }

        let ok_bb = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_bb".to_owned(),
            title: "bb_write finding".to_owned(),
            tool_name: Some("bb_write".to_owned()),
            tool_kind: None,
            locations: Vec::new(),
            raw_input: Some(json!({
                "key": "f_ok",
                "value": {"file": "src/lib.rs", "code": "nc 127.1 80", "note": "https://target.local/api?a=b"}
            })),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_bb),
            AcpPermissionDecision::Approve { .. }
        ));

        let ok_write_legit = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_write".to_owned(),
            title: "write_file reports/legit.txt".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![PathBuf::from("reports/legit.txt")],
            raw_input: Some(json!({"path": "reports/legit.txt"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_delegate_hitl(ok_write_legit, "worker", &sid, &hitl).await,
            AcpPermissionDecision::Approve { .. }
        ));
        assert_eq!(hitl_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn acp_policy_guard_it6_closes_multi_file_uri_chaining() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use qioqio_plugins::m10_safety_guard::{
            ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
        };

        struct CountingHitl(Arc<AtomicUsize>, bool);

        #[async_trait::async_trait]
        impl HitlApprover for CountingHitl {
            async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ApprovalResponse {
                    approved: self.1,
                    note: Some(if self.1 { "y" } else { "eof" }.to_owned()),
                })
            }

            async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
                Ok(AskUserResponse {
                    answered: true,
                    answer: "ok".to_owned(),
                })
            }
        }

        let tmp = TestTempDir::new("it6_hardening");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        let canon_ws = std::fs::canonicalize(&ws).unwrap();
        let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = vec![".".to_owned()];
        profile.safety.allowed_domains = vec!["target.local".to_owned()];
        profile.safety.allowed_cidrs.clear();

        let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

        let hitl_yes_calls = Arc::new(AtomicUsize::new(0));
        let hitl_yes: Arc<dyn HitlApprover> =
            Arc::new(CountingHitl(Arc::clone(&hitl_yes_calls), true));
        let hitl_eof_calls = Arc::new(AtomicUsize::new(0));
        let hitl_eof: Arc<dyn HitlApprover> =
            Arc::new(CountingHitl(Arc::clone(&hitl_eof_calls), false));
        let sid = SessionId::from_string("s-it6-unit");

        let read_chained = [
            ("url", format!("https://target.local/?a={ws_uri}#file:///etc/passwd")),
            ("url", format!("https://target.local/?a={ws_uri}?b=file:///etc/passwd")),
            ("custom", format!("{ws_uri} file:///etc/passwd")),
            ("custom", format!("{ws_uri}#file:///etc/passwd")),
            ("uri", format!("{ws_uri}#file:///etc/passwd")),
            ("path", format!("{ws_uri}#file:///etc/passwd")),
            ("url", format!("{ws_uri}+file:/etc/passwd")),
        ];

        for (field, val) in read_chained {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: "read_file src/lib.rs".to_owned(),
                tool_name: Some("read_file".to_owned()),
                tool_kind: Some("read".to_owned()),
                locations: vec![PathBuf::from("src/lib.rs")],
                raw_input: Some(json!({"path": "src/lib.rs", field: val})),
                options: Vec::new(),
            };
            assert!(
                matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
                "safe_only must deny {field}={val}"
            );
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {field}={val}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req.clone(), "worker", &sid, &hitl_eof).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl EOF must hard-deny {field}={val}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl_yes).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl y must hard-deny {field}={val}"
            );
        }

        for raw in [
            json!({"command": format!("echo https://target.local/?a={ws_uri}#file:///etc/passwd")}),
            json!({"command": format!("echo a={ws_uri}+file:///etc/passwd")}),
        ] {
            let req = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: "bash".to_owned(),
                tool_name: Some("bash".to_owned()),
                tool_kind: Some("execute".to_owned()),
                locations: Vec::new(),
                raw_input: Some(raw.clone()),
                options: Vec::new(),
            };
            assert!(
                matches!(
                    guard.evaluate_blackboard_and_workspace(&req),
                    AcpPermissionDecision::Deny { .. }
                ),
                "bb_ws must deny {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req.clone(), "worker", &sid, &hitl_eof).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl EOF must hard-deny {raw}"
            );
            assert!(
                matches!(
                    guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl_yes).await,
                    AcpPermissionDecision::Deny { .. }
                ),
                "delegate_hitl y must hard-deny {raw}"
            );
        }

        assert_eq!(hitl_eof_calls.load(Ordering::SeqCst), 0);
        assert_eq!(hitl_yes_calls.load(Ordering::SeqCst), 0);

        // Positive controls
        for url in [
            format!("{ws_uri}?v=1"),
            "https://target.local/api?a=b".to_owned(),
            "https://target.local/profile:/v1".to_owned(),
        ] {
            let ok_read = AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "ok_read".to_owned(),
                title: "read_file src/lib.rs".to_owned(),
                tool_name: Some("read_file".to_owned()),
                tool_kind: Some("read".to_owned()),
                locations: vec![PathBuf::from("src/lib.rs")],
                raw_input: Some(json!({"path": "src/lib.rs", "url": url})),
                options: Vec::new(),
            };
            assert!(matches!(
                guard.evaluate_safe_only(&ok_read),
                AcpPermissionDecision::Approve { .. }
            ));
            assert!(matches!(
                guard.evaluate_blackboard_and_workspace(&ok_read),
                AcpPermissionDecision::Approve { .. }
            ));
            assert!(matches!(
                guard.evaluate_delegate_hitl(ok_read, "worker", &sid, &hitl_yes).await,
                AcpPermissionDecision::Approve { .. }
            ));
        }
        assert_eq!(hitl_yes_calls.load(Ordering::SeqCst), 0);

        let ok_write_legit = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_write".to_owned(),
            title: "write_file reports/legit.txt".to_owned(),
            tool_name: Some("write_file".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: vec![PathBuf::from("reports/legit.txt")],
            raw_input: Some(json!({"path": "reports/legit.txt"})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_delegate_hitl(ok_write_legit, "worker", &sid, &hitl_yes).await,
            AcpPermissionDecision::Approve { .. }
        ));
        assert_eq!(hitl_yes_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn acp_policy_guard_evaluate_safe_and_blackboard_works() {
        let tmp = TestTempDir::new("acp_safe_bb");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("lib.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(ws.join(".env"), "KEY=secret\n").unwrap();
        let canon_ws = std::fs::canonicalize(&ws).unwrap();

        let mut profile = ProfileConfig::default();
        profile.sandbox.kind = SandboxKind::Local;
        profile.sandbox.writable_paths = Vec::new();
        let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

        let mk = |title: &str, name: &str, kind: Option<&str>, locs: Vec<PathBuf>, raw: Option<Value>| {
            AcpPermissionRequest {
                session_id: "s".to_owned(),
                tool_call_id: "c".to_owned(),
                title: title.to_owned(),
                tool_name: Some(name.to_owned()),
                tool_kind: kind.map(str::to_owned),
                locations: locs,
                raw_input: raw,
                options: Vec::new(),
            }
        };

        assert!(matches!(
            guard.evaluate_safe_and_blackboard(&mk("read_file lib.rs", "read_file", Some("read"), vec![PathBuf::from("lib.rs")], None)),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_safe_and_blackboard(&mk("bb_write", "bb_write", None, vec![], Some(json!({"key": "f/1", "value": "ok"})))),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_safe_and_blackboard(&mk("bb_claim_intent", "bb_claim_intent", None, vec![], Some(json!({"key": "t/1", "owner": "r"})))),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_safe_and_blackboard(&mk("write_file lib.rs", "write_file", Some("edit"), vec![PathBuf::from("lib.rs")], None)),
            AcpPermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            guard.evaluate_safe_and_blackboard(&mk("bash", "bash", Some("execute"), vec![], Some(json!({"command": "echo hi"})))),
            AcpPermissionDecision::Deny { .. }
        ));
    }

    #[test]
    fn has_provider_api_key_accepts_openrouter_and_open_router_env_vars() {
        assert!(has_provider_api_key_with("openrouter", |k| {
            (k == "OPENROUTER_API_KEY").then(|| "sk-or-dummy-test-1".to_owned())
        }));
        assert!(has_provider_api_key_with("openrouter", |k| {
            (k == "OPEN_ROUTER_API_KEY").then(|| "sk-or-dummy-test-2".to_owned())
        }));
        assert!(has_provider_api_key_with("open_router", |k| {
            (k == "OPENROUTER_API_KEY").then(|| "sk-or-dummy-test-3".to_owned())
        }));
        assert!(!has_provider_api_key_with("openrouter", |_| None));
        assert!(!has_provider_api_key_with("open_router", |k| {
            (k == "OPENROUTER_API_KEY").then(|| "   ".to_owned())
        }));
    }

    #[test]
    fn build_genai_provider_config_wires_openrouter_endpoint_override() {
        let mut profile = ProfileConfig::default();
        profile.model.provider = "openrouter".to_owned();
        profile.model.default_model = "openrouter/free".to_owned();
        profile.model.cache_mode = qioqio_core::CacheMode::Off;

        let cfg = build_genai_provider_config_with(&profile, false, |k| {
            (k == "OPENROUTER_API_KEY").then(|| "sk-or-dummy-test-cfg".to_owned())
        })
        .expect("openrouter config should build");

        assert_eq!(cfg.provider_id, "openrouter");
        assert_eq!(cfg.default_cache_hint, None);
        let endpoint = cfg
            .default_endpoint
            .as_ref()
            .expect("openrouter provider must attach EndpointOverride");
        assert_eq!(
            endpoint.base_url.as_deref(),
            Some("https://openrouter.ai/api/v1/")
        );
        assert_eq!(endpoint.adapter_kind.as_deref(), Some("open_router"));
        assert_eq!(endpoint.api_key.as_deref(), Some("sk-or-dummy-test-cfg"));

        // Verify GenaiLlmProvider accepts the EndpointOverride cleanly without network calls.
        let provider = GenaiLlmProvider::new(cfg).expect("GenaiLlmProvider must accept open_router");
        assert_eq!(provider.provider_id(), "openrouter");

        // Verify open_router alias + OPEN_ROUTER_API_KEY fallback also works.
        profile.model.provider = "open_router".to_owned();
        let cfg_alias = build_genai_provider_config_with(&profile, false, |k| {
            (k == "OPEN_ROUTER_API_KEY").then(|| "sk-or-dummy-test-alias".to_owned())
        })
        .expect("open_router alias config should build");
        assert_eq!(
            cfg_alias
                .default_endpoint
                .as_ref()
                .and_then(|e| e.api_key.as_deref()),
            Some("sk-or-dummy-test-alias")
        );

        // Fail closed when offline or key missing.
        assert!(build_genai_provider_config_with(&profile, true, |_| Some("sk".to_owned())).is_err());
        assert!(build_genai_provider_config_with(&profile, false, |_| None).is_err());
    }

    #[test]
    fn has_provider_api_key_accepts_anthropic_key_and_auth_token_fallback() {
        assert!(has_provider_api_key_with("anthropic", |k| {
            (k == "ANTHROPIC_API_KEY").then(|| "sk-ant-dummy-1".to_owned())
        }));
        assert!(has_provider_api_key_with("anthropic", |k| {
            (k == "ANTHROPIC_AUTH_TOKEN").then(|| "auth-tok-dummy-2".to_owned())
        }));
        assert!(!has_provider_api_key_with("anthropic", |_| None));
        assert!(!has_provider_api_key_with("anthropic", |k| {
            (k == "ANTHROPIC_AUTH_TOKEN").then(|| "   ".to_owned())
        }));
    }

    #[test]
    fn build_genai_provider_config_wires_anthropic_base_url_and_auth_token() {
        let mut profile = ProfileConfig::default();
        profile.model.provider = "anthropic".to_owned();
        profile.model.default_model = "claude-sonnet-4-5".to_owned();
        profile.model.cache_mode = qioqio_core::CacheMode::Off;

        // 1. Base URL without /v1 gets /v1/ appended
        let cfg = build_genai_provider_config_with(&profile, false, |k| match k {
            "ANTHROPIC_API_KEY" => Some("sk-ant-dummy-test-1".to_owned()),
            "ANTHROPIC_BASE_URL" => Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
            _ => None,
        })
        .expect("anthropic config with base url should build");

        let endpoint = cfg
            .default_endpoint
            .as_ref()
            .expect("anthropic with ANTHROPIC_BASE_URL must attach EndpointOverride");
        assert_eq!(
            endpoint.base_url.as_deref(),
            Some("https://open.bigmodel.cn/api/anthropic/v1/")
        );
        assert_eq!(endpoint.adapter_kind.as_deref(), Some("anthropic"));
        assert_eq!(endpoint.api_key.as_deref(), Some("sk-ant-dummy-test-1"));

        let provider = GenaiLlmProvider::new(cfg).expect("GenaiLlmProvider must accept anthropic");
        assert_eq!(provider.provider_id(), "anthropic");

        // 2. Base URL ending with /v1/ or /v1 normalizes to .../v1/, with ANTHROPIC_AUTH_TOKEN fallback
        for raw_url in [
            "https://open.bigmodel.cn/api/anthropic/v1/",
            "https://open.bigmodel.cn/api/anthropic/v1",
            "https://open.bigmodel.cn/api/anthropic/",
        ] {
            let cfg_norm = build_genai_provider_config_with(&profile, false, |k| match k {
                "ANTHROPIC_AUTH_TOKEN" => Some("auth-tok-dummy-test-2".to_owned()),
                "ANTHROPIC_BASE_URL" => Some(raw_url.to_owned()),
                _ => None,
            })
            .expect("anthropic config with auth token fallback should build");
            let ep = cfg_norm
                .default_endpoint
                .as_ref()
                .expect("endpoint override expected");
            assert_eq!(
                ep.base_url.as_deref(),
                Some("https://open.bigmodel.cn/api/anthropic/v1/"),
                "raw url '{raw_url}' must normalize to .../v1/"
            );
            assert_eq!(ep.adapter_kind.as_deref(), Some("anthropic"));
            assert_eq!(ep.api_key.as_deref(), Some("auth-tok-dummy-test-2"));
        }

        // 3. ANTHROPIC_BASE_URL unset or whitespace preserves default_endpoint = None
        for empty_url in [None, Some("   ".to_owned())] {
            let cfg_default = build_genai_provider_config_with(&profile, false, |k| match k {
                "ANTHROPIC_API_KEY" => Some("sk-ant-dummy-test-3".to_owned()),
                "ANTHROPIC_BASE_URL" => empty_url.clone(),
                _ => None,
            })
            .expect("anthropic config without base url should build");
            assert_eq!(cfg_default.default_endpoint, None);
        }

        // 4. Fail closed when offline or key missing
        assert!(build_genai_provider_config_with(&profile, true, |_| Some("sk".to_owned())).is_err());
        assert!(build_genai_provider_config_with(&profile, false, |_| None).is_err());
    }

    struct DummyTestExecutor {
        caps: AgentCapabilities,
    }

    impl DummyTestExecutor {
        fn new() -> Self {
            Self {
                caps: AgentCapabilities {
                    executor_kind: ExecutorKind::Native,
                    supports_mcp: false,
                    supports_streaming: false,
                    supports_blackboard: false,
                    supports_cancel: false,
                    declared_tools: Vec::new(),
                    supported_roles: vec!["reviewer".to_owned()],
                },
            }
        }
    }

    #[async_trait]
    impl AgentExecutor for DummyTestExecutor {
        fn id(&self) -> &str {
            "dummy-test-executor"
        }

        fn kind(&self) -> ExecutorKind {
            ExecutorKind::Native
        }

        fn capabilities(&self) -> &AgentCapabilities {
            &self.caps
        }

        async fn execute(
            &self,
            _task: AgentTask,
            _ctx: &ExecutionContext,
        ) -> CoreResult<AgentRunOutcome> {
            unreachable!("dummy executor is never invoked in unit test")
        }

        async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
            Ok(())
        }
    }

    #[test]
    fn should_run_hybrid_native_reviewer_live_requires_m08_and_reviewer_executor() {
        let profiles_dir = resolve_profiles_dir(None);
        let code_audit =
            load_effective_profile(&profiles_dir, None, Some("code-audit"), &[], None)
                .expect("load code-audit profile");
        let software_dev =
            load_effective_profile(&profiles_dir, None, Some("software-dev"), &[], None)
                .expect("load software-dev profile");

        let empty_executors: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
        assert!(
            !should_run_hybrid_native_reviewer(&code_audit, &empty_executors, None),
            "live run without reviewer executor must not run native reviewer"
        );

        let mut with_reviewer: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
        with_reviewer.insert("reviewer".to_owned(), Arc::new(DummyTestExecutor::new()));

        assert!(
            should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, None),
            "live code-audit run with m08_clean_critic and reviewer executor must run native reviewer"
        );
        assert!(
            !should_run_hybrid_native_reviewer(&software_dev, &with_reviewer, None),
            "live software-dev run without m08_clean_critic must not run native reviewer"
        );
    }

    #[tokio::test]
    async fn should_run_hybrid_native_reviewer_mock_script_checks_unconsumed_reviewer_turn() {
        let profiles_dir = resolve_profiles_dir(None);
        let code_audit =
            load_effective_profile(&profiles_dir, None, Some("code-audit"), &[], None)
                .expect("load code-audit profile");
        let mut with_reviewer: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
        with_reviewer.insert("reviewer".to_owned(), Arc::new(DummyTestExecutor::new()));

        let no_reviewer_json = r#"{
            "schema_version": 1,
            "turns": [
                { "role": "planner", "action": "response", "response": { "content": "plan" } },
                { "role": "worker", "action": "response", "response": { "content": "work" } }
            ]
        }"#;
        let parsed_no_rev =
            qioqio_evals::MockScript::from_json_str(no_reviewer_json, "no_rev.json")
                .expect("valid mock script");
        let script_no_rev = Arc::new(ScriptedMockLlm::from_script("mock", parsed_no_rev));
        assert!(
            !should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, Some(&script_no_rev)),
            "mock script without reviewer turn must return false even on code-audit"
        );

        let with_reviewer_json = r#"{
            "schema_version": 1,
            "turns": [
                { "role": "reviewer", "action": "response", "response": { "content": "{}" } }
            ]
        }"#;
        let parsed_with_rev =
            qioqio_evals::MockScript::from_json_str(with_reviewer_json, "with_rev.json")
                .expect("valid mock script");
        let script_with_rev = Arc::new(ScriptedMockLlm::from_script("mock", parsed_with_rev));
        assert!(
            should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, Some(&script_with_rev)),
            "mock script with unconsumed reviewer turn must return true"
        );

        let _ = script_with_rev
            .provider_for_role("reviewer")
            .complete(qioqio_core::LlmRequest {
                model: "mock".to_owned(),
                static_system_prefix: String::new(),
                messages: Vec::new(),
                tools: Vec::new(),
                visible_tool_mask: None,
                reasoning_effort: None,
                cache_hint: None,
                temperature: None,
                max_tokens: None,
                timeout_ms: None,
            })
            .await
            .expect("consume reviewer turn");
        assert!(
            !should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, Some(&script_with_rev)),
            "mock script after consuming reviewer turn must return false"
        );
    }

    #[tokio::test]
    async fn replay_stats_computes_branch_lineage_metrics_after_rollback_and_fork() {
        use qioqio_core::{AgentId, FinishReason, ToolCallId, ToolOutput};

        let tmp = TestTempDir::new("replay_stats_lineage");
        let log_path = tmp.path().join("events.jsonl");
        let log = JsonlTreeEventLog::open(&log_path).expect("open event log");
        let agent = AgentId::from_string("worker");

        let root_id = log
            .append(EventEnvelope::new(
                None,
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "start".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .expect("append root");

        // Branch A (later orphaned by rollback + fork)
        let resp_a = log
            .append(EventEnvelope::new(
                Some(root_id.clone()),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "branch a".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 100,
                        output_tokens: 20,
                        cached_tokens: 40,
                        cache_creation_tokens: 10,
                        reasoning_tokens: 5,
                    },
                    finish_reason: FinishReason::Stop,
                },
            ))
            .await
            .expect("append resp_a");
        let call_a = log
            .append(EventEnvelope::new(
                Some(resp_a),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ToolCall {
                    call_id: ToolCallId::from_string("call-a"),
                    tool_name: "read".to_owned(),
                    arguments: json!({}),
                },
            ))
            .await
            .expect("append call_a");
        let res_a = log
            .append(EventEnvelope::new(
                Some(call_a),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ToolResult {
                    call_id: ToolCallId::from_string("call-a"),
                    tool_name: "read".to_owned(),
                    output: ToolOutput::ok("a"),
                    duration_ms: 150,
                },
            ))
            .await
            .expect("append res_a");

        // Rollback to root and fork Branch B
        log.set_head(Some(root_id.clone()))
            .await
            .expect("rollback head to root");
        let resp_b = log
            .append(EventEnvelope::new(
                Some(root_id),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "branch b".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 200,
                        output_tokens: 50,
                        cached_tokens: 100,
                        cache_creation_tokens: 25,
                        reasoning_tokens: 10,
                    },
                    finish_reason: FinishReason::Stop,
                },
            ))
            .await
            .expect("append resp_b");
        let call_b = log
            .append(EventEnvelope::new(
                Some(resp_b),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ToolCall {
                    call_id: ToolCallId::from_string("call-b"),
                    tool_name: "bash_pty".to_owned(),
                    arguments: json!({}),
                },
            ))
            .await
            .expect("append call_b");
        let res_b = log
            .append(EventEnvelope::new(
                Some(call_b),
                agent,
                ExecutorKind::Native,
                EventPayload::ToolResult {
                    call_id: ToolCallId::from_string("call-b"),
                    tool_name: "bash_pty".to_owned(),
                    output: ToolOutput::ok("b"),
                    duration_ms: 320,
                },
            ))
            .await
            .expect("append res_b");

        // Active head is res_b (Branch B); Branch A must be excluded.
        let val = exec_replay(ReplayArgs {
            log: log_path.clone(),
            head: None,
            stats: true,
            json: true,
        })
        .await
        .expect("exec_replay --stats");

        assert_eq!(val["head"], json!(res_b.as_str()));
        assert_eq!(val["count"], json!(4));
        let stats = &val["stats"];
        assert_eq!(stats["total_events"], json!(4));
        assert_eq!(stats["event_type_counts"]["user_input"], json!(1));
        assert_eq!(stats["event_type_counts"]["model_response"], json!(1));
        assert_eq!(stats["event_type_counts"]["tool_call"], json!(1));
        assert_eq!(stats["event_type_counts"]["tool_result"], json!(1));
        assert_eq!(stats["tool_calls"], json!(1));
        assert_eq!(stats["tool_results"], json!(1));
        assert_eq!(stats["tool_duration_ms_total"], json!(320));
        assert_eq!(stats["usage"]["input_tokens"], json!(200));
        assert_eq!(stats["usage"]["output_tokens"], json!(50));
        assert_eq!(stats["usage"]["cached_tokens"], json!(100));
        assert_eq!(stats["usage"]["cache_creation_tokens"], json!(25));
        assert_eq!(stats["usage"]["reasoning_tokens"], json!(10));
        let hit_rate = stats["cache_hit_rate"].as_f64().expect("cache_hit_rate f64");
        assert!((hit_rate - 0.5).abs() < 1e-9);

        let text = format_replay_stats_text(&val);
        assert!(text.contains("total_events: 4"));
        assert!(text.contains("duration_ms_total=320"));
        assert!(text.contains("input=200"));
        assert!(text.contains("cached=100"));
        assert!(text.contains("50.00%"));

        // Explicit --head targets Branch A cleanly.
        let val_a = exec_replay(ReplayArgs {
            log: log_path,
            head: Some(res_a.as_str().to_owned()),
            stats: true,
            json: true,
        })
        .await
        .expect("exec_replay --stats --head res_a");
        assert_eq!(val_a["stats"]["tool_duration_ms_total"], json!(150));
        assert_eq!(val_a["stats"]["usage"]["input_tokens"], json!(100));
        let hit_a = val_a["stats"]["cache_hit_rate"]
            .as_f64()
            .expect("branch a cache_hit_rate");
        assert!((hit_a - 0.4).abs() < 1e-9);
    }

    #[tokio::test]
    async fn replay_stats_zero_input_tokens_and_preserves_default_non_stats_output() {
        use qioqio_core::{AgentId, ToolCallId, ToolOutput};

        let tmp = TestTempDir::new("replay_stats_default");
        let log_path = tmp.path().join("events.jsonl");
        let log = JsonlTreeEventLog::open(&log_path).expect("open event log");
        let agent = AgentId::from_string("worker");

        let root_id = log
            .append(EventEnvelope::new(
                None,
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "root".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .expect("append root");
        let _alt_branch = log
            .append(EventEnvelope::new(
                Some(root_id.clone()),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "alt".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .expect("append alt");

        log.set_head(Some(root_id.clone()))
            .await
            .expect("rollback to root");
        let call_id = log
            .append(EventEnvelope::new(
                Some(root_id),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ToolCall {
                    call_id: ToolCallId::from_string("c1"),
                    tool_name: "read".to_owned(),
                    arguments: json!({}),
                },
            ))
            .await
            .expect("append call");
        let res_id = log
            .append(EventEnvelope::new(
                Some(call_id),
                agent,
                ExecutorKind::Native,
                EventPayload::ToolResult {
                    call_id: ToolCallId::from_string("c1"),
                    tool_name: "read".to_owned(),
                    output: ToolOutput::ok("ok"),
                    duration_ms: 42,
                },
            ))
            .await
            .expect("append result");

        // Zero input tokens -> cache_hit_rate == 0.0 (no NaN)
        let stats_val = exec_replay(ReplayArgs {
            log: log_path.clone(),
            head: None,
            stats: true,
            json: true,
        })
        .await
        .expect("exec_replay --stats");
        assert_eq!(stats_val["head"], json!(res_id.as_str()));
        assert_eq!(stats_val["stats"]["total_events"], json!(3));
        assert_eq!(stats_val["stats"]["tool_duration_ms_total"], json!(42));
        assert_eq!(stats_val["stats"]["usage"]["input_tokens"], json!(0));
        assert_eq!(stats_val["stats"]["cache_hit_rate"], json!(0.0));

        // Non-stats mode preserves exact legacy fields and full event list when --head is omitted.
        let default_val = exec_replay(ReplayArgs {
            log: log_path,
            head: None,
            stats: false,
            json: true,
        })
        .await
        .expect("exec_replay default");
        assert!(default_val.get("stats").is_none());
        assert_eq!(default_val["head"], json!(res_id.as_str()));
        assert_eq!(default_val["count"], json!(4));
        assert_eq!(
            default_val["events"].as_array().map(Vec::len),
            Some(4)
        );
    }

    #[test]
    fn build_genai_provider_config_wires_openai_base_url() {
        let mut profile = ProfileConfig::default();
        profile.model.provider = "openai".to_owned();
        profile.model.default_model = "gpt-5-codex".to_owned();
        profile.model.cache_mode = qioqio_core::CacheMode::Off;

        let cfg = build_genai_provider_config_with(&profile, false, |k| match k {
            "OPENAI_API_KEY" => Some("sk-oa-dummy-1".to_owned()),
            "OPENAI_BASE_URL" => Some("https://proxy.example.com/custom".to_owned()),
            _ => None,
        })
        .expect("openai config with base url should build");
        let ep = cfg
            .default_endpoint
            .as_ref()
            .expect("openai with OPENAI_BASE_URL must attach EndpointOverride");
        assert_eq!(
            ep.base_url.as_deref(),
            Some("https://proxy.example.com/custom/v1/")
        );
        assert_eq!(ep.adapter_kind.as_deref(), Some("openai"));
        assert_eq!(ep.api_key.as_deref(), Some("sk-oa-dummy-1"));

        let cfg_v1 = build_genai_provider_config_with(&profile, false, |k| match k {
            "OPENAI_API_KEY" => Some("sk-oa-dummy-2".to_owned()),
            "OPENAI_BASE_URL" => Some("https://proxy.example.com/v1".to_owned()),
            _ => None,
        })
        .expect("openai config with /v1 base url");
        assert_eq!(
            cfg_v1
                .default_endpoint
                .as_ref()
                .and_then(|e| e.base_url.as_deref()),
            Some("https://proxy.example.com/v1/")
        );
    }

    #[test]
    fn discover_auto_config_overlays_orders_dedups_and_respects_disable() {
        let dir = TestTempDir::new("auto_cfg");
        let workdir = dir.path().join("ws");
        let home = dir.path().join("home");
        let xdg = dir.path().join("xdg");
        std::fs::create_dir_all(workdir.join(".qioqio")).expect("ws .qioqio");
        std::fs::create_dir_all(home.join(".qioqio")).expect("home .qioqio");
        std::fs::create_dir_all(xdg.join("qioqio-harness")).expect("xdg dir");

        let xdg_cfg = xdg.join("qioqio-harness").join("config.toml");
        let home_cfg = home.join(".qioqio").join("config.toml");
        let ws_cfg = workdir.join(".qioqio").join("config.toml");
        let extra_cfg = dir.path().join("explicit.toml");
        std::fs::write(&xdg_cfg, "[sandbox]\nkind = \"local\"\n").unwrap();
        std::fs::write(&home_cfg, "[sandbox]\nkind = \"local\"\n").unwrap();
        std::fs::write(&ws_cfg, "[sandbox]\nkind = \"local\"\n").unwrap();

        let found = discover_auto_config_overlays_with(
            &workdir,
            Some(&home),
            Some(&xdg),
            Some(extra_cfg.to_str().unwrap()),
            false,
        );
        assert_eq!(found, vec![xdg_cfg.clone(), home_cfg.clone(), ws_cfg.clone(), extra_cfg]);

        // Deduplicates when workdir == home.
        let deduped = discover_auto_config_overlays_with(&home, Some(&home), Some(&xdg), None, false);
        assert_eq!(deduped, vec![xdg_cfg, home_cfg]);

        // QIOQIO_NO_CONFIG suppresses discovery.
        let disabled = discover_auto_config_overlays_with(
            &workdir,
            Some(&home),
            Some(&xdg),
            Some("explicit.toml"),
            true,
        );
        assert!(disabled.is_empty());
    }

    #[test]
    fn apply_env_profile_defaults_detects_provider_model_and_clears_fallbacks() {
        let profiles_dir = resolve_profiles_dir(None);
        let base_profile = load_effective_profile(&profiles_dir, None, Some("software-dev"), &[], None)
            .expect("load software-dev");

        // 1. OpenAI auto-detection when ANTHROPIC_API_KEY is absent
        let mut p_openai = base_profile.clone();
        p_openai.model.fallback_models = vec!["claude-3-7-sonnet-latest".to_owned()];
        apply_env_profile_defaults_with(&mut p_openai, false, false, false, false, false, false, |k| {
            match k {
                "OPENAI_API_KEY" => Some("sk-oa".to_owned()),
                "OPENAI_MODEL" => Some("gpt-4.1".to_owned()),
                _ => None,
            }
        })
        .expect("openai auto-detect");
        assert_eq!(p_openai.model.provider, "openai");
        assert_eq!(p_openai.model.default_model, "gpt-4.1");
        assert_eq!(
            p_openai.roles.get("worker").and_then(|r| r.model.as_deref()),
            Some("gpt-4.1")
        );
        assert!(p_openai.model.fallback_models.is_empty());

        // 2. DeepSeek & OpenRouter auto-detection
        let mut p_ds = base_profile.clone();
        apply_env_profile_defaults_with(&mut p_ds, false, false, false, false, false, false, |k| {
            (k == "DEEPSEEK_API_KEY").then(|| "sk-ds".to_owned())
        })
        .expect("deepseek auto-detect");
        assert_eq!(p_ds.model.provider, "deepseek");
        assert_eq!(p_ds.model.default_model, "deepseek-chat");

        let mut p_or = base_profile.clone();
        apply_env_profile_defaults_with(&mut p_or, false, false, false, false, false, false, |k| {
            (k == "OPENROUTER_API_KEY").then(|| "sk-or".to_owned())
        })
        .expect("openrouter auto-detect");
        assert_eq!(p_or.model.provider, "openrouter");
        assert_eq!(p_or.model.default_model, "anthropic/claude-sonnet-4.5");

        // 3. ANTHROPIC_BASE_URL + ANTHROPIC_MODEL clears fallbacks & overrides native roles
        let mut p_ant = base_profile.clone();
        p_ant.model.fallback_models = vec!["claude-3-7-sonnet-latest".to_owned()];
        apply_env_profile_defaults_with(&mut p_ant, false, false, false, false, false, false, |k| {
            match k {
                "ANTHROPIC_API_KEY" => Some("sk-ant".to_owned()),
                "ANTHROPIC_BASE_URL" => Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
                "ANTHROPIC_MODEL" => Some("glm-4.7".to_owned()),
                _ => None,
            }
        })
        .expect("anthropic custom base url");
        assert_eq!(p_ant.model.provider, "anthropic");
        assert_eq!(p_ant.model.default_model, "glm-4.7");
        assert_eq!(
            p_ant.roles.get("planner").and_then(|r| r.model.as_deref()),
            Some("glm-4.7")
        );
        assert!(p_ant.model.fallback_models.is_empty());

        // 4. QIOQIO_PROVIDER / QIOQIO_MODEL / QIOQIO_SANDBOX override defaults, while mock/offline is no-op
        let mut p_q = base_profile.clone();
        apply_env_profile_defaults_with(&mut p_q, false, false, false, false, false, false, |k| {
            match k {
                "QIOQIO_PROVIDER" => Some("openrouter".to_owned()),
                "QIOQIO_MODEL" => Some("qwen/qwen3-coder".to_owned()),
                "QIOQIO_SANDBOX" => Some("local".to_owned()),
                _ => None,
            }
        })
        .expect("QIOQIO_* overrides");
        assert_eq!(p_q.model.provider, "openrouter");
        assert_eq!(p_q.model.default_model, "qwen/qwen3-coder");
        assert_eq!(p_q.sandbox.kind, SandboxKind::Local);

        let mut p_off = base_profile;
        let before_model = p_off.model.default_model.clone();
        apply_env_profile_defaults_with(&mut p_off, false, false, false, false, false, true, |_| {
            Some("ignored".to_owned())
        })
        .expect("offline no-op");
        assert_eq!(p_off.model.default_model, before_model);
    }
}
