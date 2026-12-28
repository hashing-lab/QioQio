use std::path::{Path, PathBuf};

use tracing::debug;

use crate::error::{ProfileError, ProfileResult};
use crate::schema::{ProfileConfig, UserAuxConfig};

use super::QioqioHome;
use super::merge::{deep_merge_toml, extract_user_aux_config, strip_unset_sentinels};
use super::{CliOverrides, ProfileSource};


/// Embedded Layer 1 Core Defaults TOML.
pub const CORE_DEFAULTS_TOML: &str = r#"
schema_version = 1
profile_name = "default"
description = "Core default profile for qioqio-harness"

[model]
provider = "anthropic"
default_model = "claude-sonnet-4-5"
classifier_model = "claude-3-5-haiku-latest"
fallback_models = []
reasoning_effort = "medium"
temperature = 0.2
# max_tokens is intentionally unset: the transport's adaptive output-ceiling manager
# decides per (endpoint, model) and learns the real limit at runtime.
timeout_ms = 120000
harness_hud_enabled = true
cache_mode = "ephemeral"

[model.reasoning_sandwich]
enabled = true
planning = "high"
execution = "medium"
verification = "high"

[model.failover]
cooldown_secs = 60
max_retries = 3

[scenario]
id = "software-dev"
topology = "single"
default_role = "worker"
verification_required = true
driver = "session"

[evolution]
distill_on_verified_recovery = true
min_failed_attempts_for_distill = 2
apply_only_between_sessions = true
auto_curate_mode = "prompt"
curate_min_skill_mutations = 10
curate_min_sessions_delta = 25
curate_cooldown_hours = 72
skill_probation_uses = 5

[acp_templates.pi_agent]
adapter_name = "pi-acp"
acp_command = "pi-acp"
acp_args = []
supports_mcp_injection = true
mcp_injection_mode = "both"

[acp_templates.claude_code]
adapter_name = "claude-agent-acp"
acp_command = "npx"
acp_args = ["-y", "@agentclientprotocol/claude-agent-acp"]
supports_mcp_injection = true

[acp_templates.claude_code.env]
ANTHROPIC_API_KEY = "${ANTHROPIC_API_KEY:-}"

[acp_templates.codex]
adapter_name = "codex-acp"
acp_command = "npx"
acp_args = ["-y", "@agentclientprotocol/codex-acp"]
supports_mcp_injection = true

[acp_templates.codex.env]
OPENAI_API_KEY = "${OPENAI_API_KEY:-}"

[acp_templates.antigravity]
adapter_name = "antigravity-acp"
acp_command = "agy"
acp_args = ["acp"]
supports_mcp_injection = true

[acp_templates.zcode]
adapter_name = "zcode-acp"
acp_command = "zcode-acp-server"
acp_args = []
supports_mcp_injection = true

[acp_templates.codebuddy]
adapter_name = "codebuddy-acp"
acp_command = "codebuddy"
acp_args = ["--acp"]
supports_mcp_injection = true

[acp_templates.gemini_cli]
adapter_name = "gemini-cli"
acp_command = "gemini-cli"
acp_args = ["--acp"]
supports_mcp_injection = true

[acp_templates.gemini_cli.env]
GEMINI_API_KEY = "${GEMINI_API_KEY:-}"

[acp_templates.opencode]
adapter_name = "opencode"
acp_command = "opencode"
acp_args = ["acp"]
supports_mcp_injection = true

[roles.planner]
executor = "native"
reasoning_effort = "high"

[roles.worker]
executor = "native"
reasoning_effort = "medium"

[roles.reviewer]
executor = "native"
reasoning_effort = "high"

[sandbox]
kind = "local"
writable_paths = ["."]
denied_paths = [
  ".env",
  ".env.*",
  "**/*.pem",
  "**/*.key",
  "**/id_rsa*",
  "~/.ssh/**",
  "/etc/shadow",
  "/var/run/docker.sock",
]
network_allowed = false
forbid_docker_sock = true
read_only_rootfs = false
env_allowlist = ["PATH", "HOME", "TERM", "LANG"]
worktree_auto_merge = true

[safety]
fail_closed = true
network_mode = "offline"
allowed_cidrs = []
allowed_domains = []
allowed_paths = ["."]
denied_paths = [
  ".env",
  ".env.*",
  "**/*.pem",
  "**/*.key",
  "**/id_rsa*",
  "~/.ssh/**",
  "/etc/shadow",
  "/var/run/docker.sock",
]
denied_commands = []
env_allowlist = ["PATH", "HOME", "TERM", "LANG"]
hitl_required_actions = []
pinned_constraints = []

[safety.budget]
max_steps = 64
max_tokens = 500000
max_wall_secs = 600

[plugins]
disable_scaffolds = false
disabled_tools = []
max_stop_retries = 3
enabled = [
  "m01_exact_search",
  "m02_progressive_skills",
  "m03_deferred_tools",
  "m04_state_blackboard",
  "m05_context_hygiene",
  "m06_sandbox_isolation",
  "m07_deterministic_verifier",
  "m08_clean_critic",
  "m09_model_router",
  "m10_safety_guard",
  "m11_multi_agent_orchestrator",
  "m12_temporary_scaffolds",
  "m13_output_compressor",
]

[plugins.config.m01_exact_search]
rg_binary = "rg"
default_mode = "files_with_matches"
max_results = 200
ast_grep_binary = "sg"
enable_ast_grep = true

[plugins.config.m02_progressive_skills]
skills_dirs = ["skills", ".agents/skills"]
agents_md_paths = ["AGENTS.md", "docs/AGENTS.md"]
max_inline_skill_bytes = 16384

[plugins.config.m03_deferred_tools]
defer_by_default = true
enable_codemode = true
codemode_timeout_ms = 15000

[plugins.config.m04_state_blackboard]
backend = "jsonl_git"
top_k = 32
default_lease_secs = 120
auto_project_layers = ["core", "working"]

[plugins.config.m05_context_hygiene]
spill_threshold_bytes = 16384
spill_dir = ".qioqio/spills"
compaction_message_threshold = 1000
compaction_keep_recent = 16
compaction_target_tokens = 4000
pin_safety_rules = true

[plugins.config.m06_sandbox_isolation]
auto_provision = true
worktree_base_branch = "HEAD"
serial_merge_queue = true
detect_write_conflicts = true

[plugins.config.m07_deterministic_verifier]
post_tool_commands = []
stop_verify_commands = []
max_stop_retries = 3
fail_on_missing_verifier = false

[plugins.config.m08_clean_critic]
anonymize_author = true
preserve_minority_dissent = true
verify_citations = true
min_pass_score = 0.7

[plugins.config.m09_model_router]
enable_stage_routing = true
enable_reasoning_sandwich = true
failover_cooldown_secs = 60

[plugins.config.m10_safety_guard]
fail_closed = true
require_hitl_for_high_risk = true
enable_ask_user = true
redact_secrets_in_output = true

[plugins.config.m11_multi_agent_orchestrator]
default_topology = "single"
adaptive_escalation = true
max_debate_rounds = 2
max_concurrent_workers = 4
allow_mixed_acp_native = true
frontier_pump_slice_chars = 65536
frontier_pump_extension_steps = 8
frontier_pump_extension_timeout_secs = 180
frontier_pump_max_extensions = 2
isolate_worker_cwd = true

[plugins.config.m12_temporary_scaffolds]
loop_detection_enabled = true
loop_window = 6
reflector_enabled = true
pre_completion_checklist_enabled = true
introduced_at = "2026-11-26"
expires_at = "2027-02-24"
rationale = "90-day scaffold for loop detection, reflection, and pre-completion checklist"

[plugins.config.m13_output_compressor]
enable_dehydrator = true
enable_rtk_bridge = false
enable_fingerprint_dedup = true
terse_worker_mode = false
slot_clock_enabled = true
min_compress_bytes = 128
min_spill_bytes = 4096
spill_dir = ".qioqio/spills"

[plugins.config.m14_frontier_ledger]
backend = "sqlite_wal"
circuit_breaker_strikes = 3
enable_lease_invalidation = true
isomorphic_damping_threshold = 5
enforce_evidence_events = true
max_projection_chars = 6000
default_sink_dimensions = ["access", "input"]
anneal_budget_remaining_pct = 20
synthesizer_plateau_waves = 3
synthesizer_primitive_threshold = 2
synthesizer_timeout_secs = 180
synthesizer_final_timeout_secs = 240
max_protocol_invariants = 64
evidence_clip_chars = 480
lease_health_check_timeout_ms = 150
enable_async_synthesizer = true
enable_dimension_convergence = true
enable_service_rebind = true

[plugins.config.m15_fact_cloud]
read_vaults = ["global"]
write_vault = "global"
inject_session_hint = true
max_hint_chars = 1200
allow_agent_writes = true
auto_harvest_m14_on_stop = false
"#;

/// Result of loading a 5-layer profile together with extracted auxiliary user configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedProfile {
    pub profile: ProfileConfig,
    pub user_aux: UserAuxConfig,
}

/// Sources for 5-layer profile loading:
/// `CoreDefaults -> User -> Model -> Scenario -> Project Overlays -> CLI Overlays -> CliOverrides`.
#[derive(Clone, Debug, Default)]
pub struct FiveLayerSources<'a> {
    pub user: Option<&'a ProfileSource>,
    pub model: Option<&'a ProfileSource>,
    pub scenario: Option<&'a ProfileSource>,
    pub project_overlays: &'a [ProfileSource],
    pub cli_overlays: &'a [ProfileSource],
    pub cli_overrides: Option<&'a CliOverrides>,
}

pub struct ProfileLoader;

impl ProfileLoader {
    /// Loads and validates a 5-layer profile (`Core Defaults -> User -> Model -> Scenario -> Project -> CLI`).
    pub fn load_five_layer(sources: &FiveLayerSources<'_>) -> ProfileResult<LoadedProfile> {
        let (merged, user_aux) = Self::load_five_layer_merged_table(sources)?;
        let profile: ProfileConfig = toml::Value::Table(merged)
            .try_into()
            .map_err(|err| ProfileError::Deserialize(err.to_string()))?;
        profile.validate()?;
        Ok(LoadedProfile { profile, user_aux })
    }

    /// Merges all 5 layers into a sanitized `toml::Table` and extracts `UserAuxConfig`.
    pub fn load_five_layer_merged_table(
        sources: &FiveLayerSources<'_>,
    ) -> ProfileResult<(toml::Table, UserAuxConfig)> {
        let mut base = toml::from_str::<toml::Table>(CORE_DEFAULTS_TOML)
            .map_err(|err| ProfileError::toml_parse("core_defaults", err))?;

        if let Some(user_src) = sources.user {
            debug!(layer = "user", source = %user_src.label(), "merging user profile layer");
            let overlay = user_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        if let Some(model_src) = sources.model {
            debug!(layer = "model", source = %model_src.label(), "merging model profile layer");
            let overlay = model_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        if let Some(scenario_src) = sources.scenario {
            debug!(layer = "scenario", source = %scenario_src.label(), "merging scenario profile layer");
            let overlay = scenario_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        for project_src in sources.project_overlays {
            debug!(layer = "project", source = %project_src.label(), "merging project profile layer");
            let overlay = project_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        for cli_src in sources.cli_overlays {
            debug!(layer = "cli_file", source = %cli_src.label(), "merging CLI file profile layer");
            let overlay = cli_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        if let Some(overrides) = sources.cli_overrides
            && !overrides.is_empty()
        {
            debug!(layer = "cli_overrides", "merging structured CLI overrides");
            overrides.apply_to_table(&mut base)?;
        }

        let mut root_value = toml::Value::Table(base);
        strip_unset_sentinels(&mut root_value);

        let mut table = match root_value {
            toml::Value::Table(table) => table,
            _ => {
                return Err(ProfileError::Deserialize(
                    "merged root profile must be a TOML table".to_owned(),
                ));
            }
        };
        let user_aux = extract_user_aux_config(&mut table);
        Ok((table, user_aux))
    }

    /// Loads and validates a 4-layer profile (`Core Defaults -> Model -> Scenario -> CLI`).
    pub fn load(
        model: Option<&ProfileSource>,
        scenario: Option<&ProfileSource>,
        cli_file: Option<&ProfileSource>,
        cli_overrides: Option<&CliOverrides>,
    ) -> ProfileResult<ProfileConfig> {
        let merged = Self::load_merged_table(model, scenario, cli_file, cli_overrides)?;
        let config: ProfileConfig = toml::Value::Table(merged)
            .try_into()
            .map_err(|err| ProfileError::Deserialize(err.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Merges all 4 layers into a sanitized `toml::Table` without deserializing yet.
    pub fn load_merged_table(
        model: Option<&ProfileSource>,
        scenario: Option<&ProfileSource>,
        cli_file: Option<&ProfileSource>,
        cli_overrides: Option<&CliOverrides>,
    ) -> ProfileResult<toml::Table> {
        let mut base = toml::from_str::<toml::Table>(CORE_DEFAULTS_TOML)
            .map_err(|err| ProfileError::toml_parse("core_defaults", err))?;

        if let Some(model_src) = model {
            debug!(layer = "model", source = %model_src.label(), "merging model profile layer");
            let overlay = model_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        if let Some(scenario_src) = scenario {
            debug!(layer = "scenario", source = %scenario_src.label(), "merging scenario profile layer");
            let overlay = scenario_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        if let Some(cli_src) = cli_file {
            debug!(layer = "cli_file", source = %cli_src.label(), "merging CLI file profile layer");
            let overlay = cli_src.parse_table()?;
            deep_merge_toml(&mut base, &overlay)?;
        }

        if let Some(overrides) = cli_overrides
            && !overrides.is_empty()
        {
            debug!(layer = "cli_overrides", "merging structured CLI overrides");
            overrides.apply_to_table(&mut base)?;
        }

        let mut root_value = toml::Value::Table(base);
        strip_unset_sentinels(&mut root_value);

        match root_value {
            toml::Value::Table(table) => Ok(table),
            _ => Err(ProfileError::Deserialize(
                "merged root profile must be a TOML table".to_owned(),
            )),
        }
    }

    /// Convenience loader resolving `<profiles_dir>/models/<model>.toml` and
    /// `<profiles_dir>/scenarios/<scenario>.toml`.
    pub fn from_profiles_dir(
        profiles_dir: impl AsRef<Path>,
        model_name: Option<&str>,
        scenario_name: Option<&str>,
        cli_overrides: Option<&CliOverrides>,
    ) -> ProfileResult<ProfileConfig> {
        let dir = profiles_dir.as_ref();

        let model_source = match model_name {
            Some(name) => {
                let path = resolve_named_profile(dir, "models", name)?;
                Some(ProfileSource::file(path))
            }
            None => None,
        };

        let scenario_source = match scenario_name {
            Some(name) => {
                let path = resolve_named_profile(dir, "scenarios", name)?;
                Some(ProfileSource::file(path))
            }
            None => None,
        };

        Self::load(
            model_source.as_ref(),
            scenario_source.as_ref(),
            None,
            cli_overrides,
        )
    }

    /// Discovers all `.toml` files under `<profiles_dir>/models` and `<profiles_dir>/scenarios`,
    /// sorted deterministically by path.
    pub fn discover_profiles(
        profiles_dir: impl AsRef<Path>,
    ) -> ProfileResult<(Vec<PathBuf>, Vec<PathBuf>)> {
        let dir = profiles_dir.as_ref();
        let models = collect_toml_files(&dir.join("models"))?;
        let scenarios = collect_toml_files(&dir.join("scenarios"))?;
        Ok((models, scenarios))
    }
}

/// Loads a 5-layer profile (`CoreDefaults -> User ($QIOQIO_HOME/config.toml) -> Model -> Scenario -> CLI`),
/// returning both the validated `ProfileConfig` and extracted `UserAuxConfig`.
pub fn load_effective_profile_with_user(
    profiles_dir: &Path,
    qioqio_home: Option<&Path>,
    model_profile: Option<&str>,
    scenario_profile: Option<&str>,
    cli_overlays: &[PathBuf],
    cli_overrides: Option<&CliOverrides>,
) -> ProfileResult<(ProfileConfig, UserAuxConfig)> {
    let model_src = model_profile
        .map(|name| resolve_named_profile(profiles_dir, "models", name))
        .transpose()?
        .map(ProfileSource::file);
    let scenario_src = scenario_profile
        .map(|name| resolve_named_profile(profiles_dir, "scenarios", name))
        .transpose()?
        .map(ProfileSource::file);

    let no_config = std::env::var("QIOQIO_NO_CONFIG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let user_src = if let Some(home) = qioqio_home {
        let cfg_path = QioqioHome::config_path(home);
        cfg_path.is_file().then(|| ProfileSource::file(cfg_path))
    } else if !no_config {
        let resolved = QioqioHome::resolve(None);
        let cfg_path = QioqioHome::config_path(&resolved);
        cfg_path.is_file().then(|| ProfileSource::file(cfg_path))
    } else {
        None
    };

    let cli_sources: Vec<ProfileSource> = cli_overlays
        .iter()
        .map(|p| {
            if p.is_file() {
                Ok(ProfileSource::file(p))
            } else {
                Err(ProfileError::NotFound(p.display().to_string()))
            }
        })
        .collect::<ProfileResult<Vec<_>>>()?;

    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: user_src.as_ref(),
        model: model_src.as_ref(),
        scenario: scenario_src.as_ref(),
        project_overlays: &[],
        cli_overlays: &cli_sources,
        cli_overrides,
    })?;
    Ok((loaded.profile, loaded.user_aux))
}

fn resolve_named_profile(profiles_dir: &Path, subdir: &str, name: &str) -> ProfileResult<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ProfileError::NotFound(format!("{subdir}/<empty>")));
    }

    let as_path = Path::new(trimmed);
    if as_path.is_file() {
        return Ok(as_path.to_path_buf());
    }

    if subdir == "scenarios" {
        let base_stem = trimmed.strip_suffix(".toml").unwrap_or(trimmed);
        let normalized = crate::recommender::normalize_scenario_name(base_stem);
        let canonical_candidate = profiles_dir.join(subdir).join(format!("{normalized}.toml"));
        if canonical_candidate.is_file() {
            return Ok(canonical_candidate);
        }
    }

    let file_name = if trimmed.ends_with(".toml") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.toml")
    };
    let candidate = profiles_dir.join(subdir).join(file_name);
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(ProfileError::NotFound(candidate.display().to_string()))
    }
}

fn collect_toml_files(dir: &Path) -> ProfileResult<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|err| ProfileError::read_file(dir, err))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("toml") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}
