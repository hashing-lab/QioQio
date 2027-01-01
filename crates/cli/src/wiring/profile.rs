use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use qioqio_core::{ExecutorKindTag, SandboxKind};
use qioqio_profiles::{
    CliOverrides, FiveLayerSources, LoadedProfile, ProfileConfig, ProfileLoader, ProfileSource,
    QioqioHome, TopologyKind, canonical_scenario_alias,
};

use crate::commands::RunArgs;

pub fn resolve_profiles_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Some(env_dir) = std::env::var_os("QIOQIO_PROFILES_DIR").filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(env_dir);
        if candidate.join("scenarios").is_dir() {
            return candidate;
        }
    }
    // Anchor automatic discovery to the harness installation before CWD so an
    // untrusted repository containing `./profiles/scenarios` cannot hijack loading.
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
    let cwd_profiles = PathBuf::from("profiles");
    if cwd_profiles.join("scenarios").is_dir() {
        return cwd_profiles;
    }
    PathBuf::from("/etc/qioqio-harness/profiles")
}

pub(crate) fn resolve_builtin_skills_dir() -> Option<PathBuf> {
    let has_builtin = |dir: &Path| {
        dir.join("cyber/SKILL.md").is_file()
            || dir.join("smart-contract-audit/SKILL.md").is_file()
            || dir.join("ctf-pentest/SKILL.md").is_file()
    };
    if let Some(env_dir) = std::env::var_os("QIOQIO_SKILLS_DIR").filter(|s| !s.is_empty())
        && let Ok(p) = std::fs::canonicalize(env_dir)
        && p.is_dir()
    {
        return Some(p);
    }
    // The launch directory can belong to the target workspace. Anchor automatic
    // discovery to the harness installation so that workspace files cannot inherit trust.
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            let candidate = anc.join("skills");
            if has_builtin(&candidate) {
                return Some(candidate);
            }
        }
    }
    let manifest_skills = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    if has_builtin(&manifest_skills) {
        return Some(manifest_skills);
    }
    None
}

/// Resolves the trusted built-in skill directories exposed to a Desktop hosted session
/// for `profile`. Keeps `minimal` and general dev scenarios lean (4 baseline desktop skills)
/// while unlocking specialized security/audit skills (and any explicit `force_enable` skills)
/// when the active scenario enters `cyber`, `code-audit`, or `zero-day-audit`.
pub(crate) fn hosted_builtin_skill_roots(profile: &ProfileConfig) -> Vec<PathBuf> {
    let Some(root) = resolve_builtin_skills_dir() else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut push_sub = |sub: &str| {
        let trimmed = sub.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed == "."
            || trimmed == ".."
        {
            return;
        }
        let cand = root.join(trimmed);
        if cand.is_dir() && !dirs.contains(&cand) {
            dirs.push(cand);
        }
    };
    for base in [
        "qioqio-desktop-ui",
        "deep-research",
        "task-monitor-web",
        "grill-me",
    ] {
        push_sub(base);
    }
    for forced in &profile.plugins.config.m02_progressive_skills.force_enable {
        push_sub(forced);
    }
    for imprint_only in &profile
        .plugins
        .config
        .m02_progressive_skills
        .imprint_only_skills
    {
        push_sub(imprint_only);
    }
    for sub_imprint_only in &profile
        .plugins
        .config
        .m11_multi_agent_orchestrator
        .subagent_imprint_only_skills
    {
        push_sub(sub_imprint_only);
    }
    match profile.scenario.id.as_str() {
        "cyber" | "pentest-ctf" => {
            for name in [
                "cyber",
                "cyber-matrix",
                "cyber-session",
                "cyber-playbooks",
                "ctf-pentest",
                "code-audit",
                "smart-contract-audit",
                "zero-day-audit",
            ] {
                push_sub(name);
            }
        }
        "code-audit" => {
            for name in ["code-audit", "smart-contract-audit"] {
                push_sub(name);
            }
        }
        "zero-day-audit" => {
            for name in ["zero-day-audit", "code-audit", "smart-contract-audit"] {
                push_sub(name);
            }
        }
        _ => {}
    }
    dirs
}

/// Resolves trusted isolated skill overlay directories from `QIOQIO_SKILL_OVERLAY_DIR`
/// (colon/comma-separated) plus default `$QIOQIO_HOME/skill_overlays` when present on disk.
pub(crate) fn resolve_skill_overlay_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_if_dir = |raw: PathBuf| {
        if let Ok(canon) = std::fs::canonicalize(&raw)
            && canon.is_dir()
            && !dirs.contains(&canon)
        {
            dirs.push(canon);
        }
    };
    if let Some(env_val) = std::env::var_os("QIOQIO_SKILL_OVERLAY_DIR") {
        let s = env_val.to_string_lossy();
        for part in s.split([':', ',']) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                push_if_dir(PathBuf::from(trimmed));
            }
        }
    }
    let home = qioqio_profiles::loader::QioqioHome::resolve(None);
    let default_overlay = home.join("skill_overlays");
    if default_overlay.is_dir() {
        push_if_dir(default_overlay);
    }
    dirs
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
    if subdir == "scenarios"
        && let Some(canonical) = canonical_scenario_alias(trimmed)
    {
        let canonical_candidate = profiles_dir.join(subdir).join(format!("{canonical}.toml"));
        if canonical_candidate.is_file() {
            return Ok(canonical_candidate);
        }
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

fn overlays_to_sources(overlays: &[PathBuf]) -> Result<Vec<ProfileSource>> {
    let mut sources = Vec::with_capacity(overlays.len());
    for overlay_path in overlays {
        if !overlay_path.is_file() {
            bail!(
                "profile overlay file '{}' does not exist",
                overlay_path.display()
            );
        }
        sources.push(ProfileSource::file(overlay_path));
    }
    Ok(sources)
}

#[allow(clippy::too_many_arguments)]
pub fn load_effective_profile(
    profiles_dir: &Path,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
) -> Result<ProfileConfig> {
    let model_src = model_profile
        .map(|name| resolve_named_profile_path(profiles_dir, "models", name))
        .transpose()?
        .map(ProfileSource::file);
    let scenario_src = scenario_profile
        .map(|name| resolve_named_profile_path(profiles_dir, "scenarios", name))
        .transpose()?
        .map(ProfileSource::file);
    let cli_sources = overlays_to_sources(overlays)?;
    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: None,
        model: model_src.as_ref(),
        scenario: scenario_src.as_ref(),
        project_overlays: &[],
        cli_overlays: &cli_sources,
        cli_overrides,
    })?;
    Ok(loaded.profile)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_effective_profile_5layer_with(
    profiles_dir: &Path,
    workdir: &Path,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    cli_overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
    qioqio_home: Option<&Path>,
    xdg_config_home: Option<&Path>,
    explicit_config_env: Option<&str>,
    disable_config: bool,
) -> Result<(LoadedProfile, bool)> {
    load_effective_profile_5layer_with_trust(
        profiles_dir,
        workdir,
        model_profile,
        scenario_profile,
        cli_overlays,
        cli_overrides,
        qioqio_home,
        xdg_config_home,
        explicit_config_env,
        disable_config,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn load_effective_profile_5layer_with_trust(
    profiles_dir: &Path,
    workdir: &Path,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    cli_overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
    qioqio_home: Option<&Path>,
    xdg_config_home: Option<&Path>,
    explicit_config_env: Option<&str>,
    disable_config: bool,
    untrusted_repo: bool,
) -> Result<(LoadedProfile, bool)> {
    let model_src = model_profile
        .map(|name| resolve_named_profile_path(profiles_dir, "models", name))
        .transpose()?
        .map(ProfileSource::file);
    let scenario_src = scenario_profile
        .map(|name| resolve_named_profile_path(profiles_dir, "scenarios", name))
        .transpose()?
        .map(ProfileSource::file);

    let mut seen = BTreeSet::new();
    let mut user_src: Option<ProfileSource> = None;
    let mut project_sources: Vec<ProfileSource> = Vec::new();
    let mut cli_sources: Vec<ProfileSource> = Vec::new();

    if !disable_config {
        let user_candidate = qioqio_home
            .map(QioqioHome::config_path)
            .filter(|p| p.is_file())
            .or_else(|| {
                xdg_config_home
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.join("qioqio-harness").join("config.toml"))
                    .filter(|p| p.is_file())
            });
        if let Some(p) = user_candidate {
            let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen.insert(key) {
                user_src = Some(ProfileSource::file(p));
            }
        }

        if !untrusted_repo {
            for rel in [".qioqio/config.toml", ".qioqio/profile.toml"] {
                let p = workdir.join(rel);
                if p.is_file() {
                    let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                    if seen.insert(key) {
                        project_sources.push(ProfileSource::file(p));
                    }
                }
            }
        }

        if let Some(explicit) = explicit_config_env.map(str::trim).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(explicit);
            if !p.is_file() {
                bail!("profile overlay file '{}' does not exist", p.display());
            }
            let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen.insert(key) {
                cli_sources.push(ProfileSource::file(p));
            }
        }
    }

    for overlay_path in cli_overlays {
        if !overlay_path.is_file() {
            bail!(
                "profile overlay file '{}' does not exist",
                overlay_path.display()
            );
        }
        let key = std::fs::canonicalize(overlay_path).unwrap_or_else(|_| overlay_path.clone());
        if seen.insert(key) {
            cli_sources.push(ProfileSource::file(overlay_path));
        }
    }

    let has_overlays =
        user_src.is_some() || !project_sources.is_empty() || !cli_sources.is_empty();
    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: user_src.as_ref(),
        model: model_src.as_ref(),
        scenario: scenario_src.as_ref(),
        project_overlays: &project_sources,
        cli_overlays: &cli_sources,
        cli_overrides,
    })?;
    Ok((loaded, has_overlays))
}

#[allow(clippy::too_many_arguments)]
pub fn load_effective_profile_5layer(
    profiles_dir: &Path,
    workdir: &Path,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    cli_overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
) -> Result<(LoadedProfile, bool)> {
    load_effective_profile_5layer_for_repo(
        profiles_dir,
        workdir,
        model_profile,
        scenario_profile,
        cli_overlays,
        cli_overrides,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn load_effective_profile_5layer_for_repo(
    profiles_dir: &Path,
    workdir: &Path,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    cli_overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
    untrusted_repo: bool,
) -> Result<(LoadedProfile, bool)> {
    if cfg!(test) {
        return load_effective_profile_5layer_with_trust(
            profiles_dir,
            workdir,
            model_profile,
            scenario_profile,
            cli_overlays,
            cli_overrides,
            None,
            None,
            None,
            true,
            untrusted_repo,
        );
    }
    let disable_config = std::env::var("QIOQIO_NO_CONFIG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let qioqio_home = QioqioHome::resolve(None);
    let qioqio_home_opt = Some(qioqio_home.as_path());
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    let explicit_cfg = std::env::var("QIOQIO_CONFIG").ok();
    load_effective_profile_5layer_with_trust(
        profiles_dir,
        workdir,
        model_profile,
        scenario_profile,
        cli_overlays,
        cli_overrides,
        qioqio_home_opt,
        xdg.as_deref(),
        explicit_cfg.as_deref(),
        disable_config,
        untrusted_repo,
    )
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

pub(crate) fn build_cli_overrides(args: &RunArgs) -> Result<CliOverrides> {
    let mut ov = CliOverrides {
        model: args.model.clone(),
        provider: args.provider.clone(),
        context_window: args.context_window,
        compaction_trigger_pct: args.compaction_trigger_pct,
        compaction_token_threshold: args.compaction_token_threshold,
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
    if args.web_research {
        ov.apply_expr("plugins.config.web_research.enabled=true")?;
    } else if args.no_web_research {
        ov.apply_expr("plugins.config.web_research.enabled=false")?;
    }
    Ok(ov)
}

pub(crate) fn is_offline_env() -> bool {
    std::env::var("QIOQIO_OFFLINE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub(super) fn has_provider_api_key_with(provider: &str, get_env: impl Fn(&str) -> Option<String>) -> bool {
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

pub(crate) fn normalize_v1_base_url(raw_base_url: &str) -> String {
    let stripped = raw_base_url.trim().trim_end_matches('/');
    if crate::auth::has_versioned_api_path(stripped) {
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

#[cfg(test)]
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

    if let Some(env_chain) = super::llm_chain::resolve_env_llm_chain_with(&get_env) {
        let primary = env_chain.primary();
        if !explicit_provider {
            profile.model.provider = primary.protocol.adapter_kind().to_owned();
        }
        if !explicit_model {
            override_default_and_native_roles(profile, &primary.model);
            profile.model.classifier_model = Some(primary.model.clone());
        }
        profile.validate()?;
        return Ok(());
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

pub(crate) fn apply_env_context_overrides_with(
    profile: &mut ProfileConfig,
    explicit_context_window: bool,
    explicit_compaction_trigger_pct: bool,
    explicit_compaction_token_threshold: bool,
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if !explicit_context_window
        && let Some(raw) = non_empty_env(&get_env, "QIOQIO_CONTEXT_WINDOW")
    {
        let parsed: u64 = raw.parse().map_err(|_| {
            anyhow::anyhow!("invalid QIOQIO_CONTEXT_WINDOW='{raw}'; expected positive integer tokens")
        })?;
        profile.model.context_window = Some(parsed);
    }
    if !explicit_compaction_trigger_pct
        && let Some(raw) = non_empty_env(&get_env, "QIOQIO_COMPACTION_TRIGGER_PCT")
    {
        let parsed: u8 = raw.parse().map_err(|_| {
            anyhow::anyhow!(
                "invalid QIOQIO_COMPACTION_TRIGGER_PCT='{raw}'; expected integer within 10..=98"
            )
        })?;
        profile.plugins.config.m05_context_hygiene.compaction_trigger_pct = parsed;
    }
    if !explicit_compaction_token_threshold
        && let Some(raw) = non_empty_env(&get_env, "QIOQIO_COMPACTION_TOKEN_THRESHOLD")
    {
        let parsed: u64 = raw.parse().map_err(|_| {
            anyhow::anyhow!(
                "invalid QIOQIO_COMPACTION_TOKEN_THRESHOLD='{raw}'; expected positive integer tokens"
            )
        })?;
        profile.model.compaction_token_threshold = Some(parsed);
    }
    profile.validate()?;
    Ok(())
}

pub(crate) fn apply_env_web_research_override_with(
    profile: &mut ProfileConfig,
    explicit_web_research: bool,
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if explicit_web_research {
        return Ok(());
    }
    if let Some(raw) = non_empty_env(&get_env, "QIOQIO_WEB_RESEARCH") {
        let enabled = match raw.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => bail!(
                "invalid QIOQIO_WEB_RESEARCH='{raw}'; expected boolean (1|0|true|false|yes|no|on|off)"
            ),
        };
        profile.plugins.config.web_research.enabled = enabled;
        return Ok(());
    }
    if non_empty_env(&get_env, "QIOQIO_OFFLINE")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    {
        profile.plugins.config.web_research.enabled = false;
    }
    Ok(())
}

pub(crate) fn apply_env_web_research_override(
    profile: &mut ProfileConfig,
    explicit_web_research: bool,
) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    apply_env_web_research_override_with(profile, explicit_web_research, |k| std::env::var(k).ok())
}

pub(crate) fn apply_env_context_overrides(
    profile: &mut ProfileConfig,
    explicit_context_window: bool,
    explicit_compaction_trigger_pct: bool,
    explicit_compaction_token_threshold: bool,
) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    apply_env_context_overrides_with(
        profile,
        explicit_context_window,
        explicit_compaction_trigger_pct,
        explicit_compaction_token_threshold,
        |k| std::env::var(k).ok(),
    )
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

pub(super) fn expand_env_template(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        if let Some((var, default_val)) = inner.split_once(":-") {
            return std::env::var(var).unwrap_or_else(|_| default_val.to_owned());
        }
        return std::env::var(inner).unwrap_or_default();
    }
    raw.to_owned()
}
