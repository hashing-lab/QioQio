use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;

use qioqio_core::{
    BudgetLimits, CacheMode, ExecutorKind, ExecutorKindTag, ReasoningEffort, SandboxKind,
    SandboxSpec,
};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{ProfileError, ProfileResult};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

pub const KNOWN_PLUGIN_IDS: &[&str] = &[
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
];

pub const SCAFFOLD_PLUGIN_IDS: &[&str] = &["m12_temporary_scaffolds"];

fn default_true() -> bool {
    true
}

fn deserialize_sandbox_kind<'de, D>(deserializer: D) -> Result<SandboxKind, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    match raw.as_str() {
        "local" => Ok(SandboxKind::Local),
        "git_worktree" | "worktree" => Ok(SandboxKind::GitWorktree),
        "docker" => Ok(SandboxKind::Docker),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["local", "git_worktree", "worktree", "docker"],
        )),
    }
}

fn default_denied_paths() -> Vec<String> {
    vec![
        ".env".to_owned(),
        ".env.*".to_owned(),
        "**/*.pem".to_owned(),
        "**/*.key".to_owned(),
        "**/id_rsa*".to_owned(),
        "~/.ssh/**".to_owned(),
        "/etc/shadow".to_owned(),
        "/var/run/docker.sock".to_owned(),
    ]
}

fn default_env_allowlist() -> Vec<String> {
    vec![
        "PATH".to_owned(),
        "HOME".to_owned(),
        "TERM".to_owned(),
        "LANG".to_owned(),
    ]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyKind {
    #[default]
    Single,
    OrchestratorWorker,
    BlackboardSwarm,
    GroupDebate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlackboardBackend {
    #[default]
    JsonlGit,
    SqliteWal,
    InMemory,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    #[default]
    Offline,
    ScopedWhitelist,
    Unrestricted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpPermissionPolicyConfig {
    #[default]
    ApproveSafeOnly,
    ApproveSafeAndBlackboard,
    ApproveBlackboardAndWorkspace,
    DelegateHitl,
    DenyAll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpMcpInjectionMode {
    #[default]
    AcpNative,
    PiMcpJson,
    Both,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub schema_version: u32,
    pub profile_name: String,
    #[serde(default)]
    pub description: String,
    pub model: ModelDefaultsConfig,
    pub scenario: ScenarioMetaConfig,
    #[serde(default)]
    pub roles: BTreeMap<String, RoleBinding>,
    #[serde(default)]
    pub acp_templates: BTreeMap<String, AcpTemplate>,
    pub plugins: PluginsConfig,
    pub safety: SafetyConfig,
    pub sandbox: SandboxConfig,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            profile_name: "default".to_owned(),
            description: "Default qioqio-harness profile".to_owned(),
            model: ModelDefaultsConfig::default(),
            scenario: ScenarioMetaConfig::default(),
            roles: BTreeMap::new(),
            acp_templates: AcpTemplate::builtin_presets(),
            plugins: PluginsConfig::default(),
            safety: SafetyConfig::default(),
            sandbox: SandboxConfig::default(),
        }
    }
}

impl ProfileConfig {
    pub fn validate(&self) -> ProfileResult<()> {
        if self.schema_version == 0 {
            return Err(ProfileError::validation(
                "schema_version",
                "schema_version must be >= 1",
            ));
        }

        if self.model.default_model.trim().is_empty() {
            return Err(ProfileError::validation(
                "model.default_model",
                "default_model must not be empty",
            ));
        }

        if let Some(temp) = self.model.temperature
            && (!temp.is_finite() || !(0.0..=2.0).contains(&temp))
        {
            return Err(ProfileError::validation(
                "model.temperature",
                "temperature must be finite and within 0.0..=2.0",
            ));
        }

        if self.plugins.config.m11_multi_agent_orchestrator.max_debate_rounds > 2 {
            return Err(ProfileError::validation(
                "plugins.config.m11_multi_agent_orchestrator.max_debate_rounds",
                "max_debate_rounds must be <= 2",
            ));
        }

        for plugin_id in &self.plugins.enabled {
            if !KNOWN_PLUGIN_IDS.contains(&plugin_id.as_str()) {
                return Err(ProfileError::validation(
                    "plugins.enabled",
                    format!("unknown plugin id '{plugin_id}'"),
                ));
            }
        }

        let verifier_enabled = self
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m07_deterministic_verifier");
        if verifier_enabled
            && (self.plugins.max_stop_retries < 1
                || self.plugins.config.m07_deterministic_verifier.max_stop_retries < 1)
        {
            return Err(ProfileError::validation(
                "plugins.max_stop_retries",
                "max_stop_retries must be >= 1 when m07_deterministic_verifier is enabled",
            ));
        }

        for (idx, layer) in self
            .plugins
            .config
            .m04_state_blackboard
            .auto_project_layers
            .iter()
            .enumerate()
        {
            match layer.trim().to_ascii_lowercase().as_str() {
                "core" | "working" | "archive" => {}
                other => {
                    return Err(ProfileError::validation(
                        format!(
                            "plugins.config.m04_state_blackboard.auto_project_layers[{idx}]"
                        ),
                        format!(
                            "invalid blackboard layer '{other}' (expected 'core', 'working', or 'archive')"
                        ),
                    ));
                }
            }
        }

        let min_score = self.plugins.config.m08_clean_critic.min_pass_score;
        if !min_score.is_finite() || !(0.0..=1.0).contains(&min_score) {
            return Err(ProfileError::validation(
                "plugins.config.m08_clean_critic.min_pass_score",
                "min_pass_score must be finite and within 0.0..=1.0",
            ));
        }

        for (criterion, weight) in &self.plugins.config.m08_clean_critic.rubric_weights {
            if !weight.is_finite() || *weight < 0.0 {
                return Err(ProfileError::validation(
                    format!("plugins.config.m08_clean_critic.rubric_weights.{criterion}"),
                    "rubric weight must be finite and >= 0.0",
                ));
            }
        }

        if self.safety.budget.max_steps == 0
            || self.safety.budget.max_tokens == 0
            || self.safety.budget.max_wall_secs == 0
        {
            return Err(ProfileError::validation(
                "safety.budget",
                "max_steps, max_tokens, and max_wall_secs must all be > 0",
            ));
        }

        for cidr in &self.safety.allowed_cidrs {
            validate_cidr(cidr)?;
        }

        if !self.sandbox.forbid_docker_sock {
            return Err(ProfileError::validation(
                "sandbox.forbid_docker_sock",
                "forbid_docker_sock must remain true (host docker.sock mount is forbidden)",
            ));
        }

        for path in &self.sandbox.writable_paths {
            if contains_docker_sock(path) {
                return Err(ProfileError::validation(
                    "sandbox.writable_paths",
                    format!("docker.sock is forbidden in writable_paths ('{path}')"),
                ));
            }
        }

        for path in &self.safety.allowed_paths {
            if contains_docker_sock(path) {
                return Err(ProfileError::validation(
                    "safety.allowed_paths",
                    format!("docker.sock is forbidden in allowed_paths ('{path}')"),
                ));
            }
        }

        if self.sandbox.kind == SandboxKind::Docker {
            let empty_image = self
                .sandbox
                .docker_image
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty);
            if empty_image {
                return Err(ProfileError::validation(
                    "sandbox.docker_image",
                    "docker_image must be non-empty when sandbox.kind == 'docker'",
                ));
            }
        }

        if let Some(cpu) = self.sandbox.cpu_limit
            && (!cpu.is_finite() || cpu <= 0.0)
        {
            return Err(ProfileError::validation(
                "sandbox.cpu_limit",
                "cpu_limit must be finite and > 0.0",
            ));
        }

        if let Some(mem) = self.sandbox.memory_limit_mb
            && mem == 0
        {
            return Err(ProfileError::validation(
                "sandbox.memory_limit_mb",
                "memory_limit_mb must be > 0",
            ));
        }

        if self.safety.network_mode == NetworkPolicy::Offline && self.sandbox.network_allowed {
            return Err(ProfileError::validation(
                "sandbox.network_allowed",
                "sandbox.network_allowed cannot be true when safety.network_mode is 'offline'",
            ));
        }

        if self.safety.fail_closed {
            if self.safety.network_mode == NetworkPolicy::Unrestricted {
                return Err(ProfileError::validation(
                    "safety.network_mode",
                    "fail_closed forbids network_mode = 'unrestricted'",
                ));
            }

            if (self.sandbox.network_allowed
                || self.safety.network_mode == NetworkPolicy::ScopedWhitelist)
                && self.safety.allowed_cidrs.is_empty()
                && self.safety.allowed_domains.is_empty()
            {
                return Err(ProfileError::validation(
                    "safety.allowed_cidrs",
                    "fail_closed requires non-empty allowed_cidrs or allowed_domains when network_allowed or scoped_whitelist is active",
                ));
            }
        }

        for (role_name, binding) in &self.roles {
            if let Some(temp) = binding.temperature
                && (!temp.is_finite() || !(0.0..=2.0).contains(&temp))
            {
                return Err(ProfileError::validation(
                    format!("roles.{role_name}.temperature"),
                    "temperature must be finite and within 0.0..=2.0",
                ));
            }
            binding
                .to_executor_kind(&self.acp_templates)
                .map_err(|err| {
                    ProfileError::validation(format!("roles.{role_name}"), err.to_string())
                })?;
        }

        Ok(())
    }
}

fn contains_docker_sock(path: &str) -> bool {
    path.to_ascii_lowercase().contains("docker.sock")
}

fn validate_cidr(cidr: &str) -> ProfileResult<()> {
    let trimmed = cidr.trim();
    if trimmed != cidr || trimmed.is_empty() {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': empty or contains surrounding whitespace"),
        ));
    }

    let Some((ip_str, prefix_str)) = cidr.split_once('/') else {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': missing '/' prefix length"),
        ));
    };

    if prefix_str.contains('/') {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': multiple '/' separators"),
        ));
    }

    let ip = IpAddr::from_str(ip_str).map_err(|err| {
        ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': invalid IP address ({err})"),
        )
    })?;

    if prefix_str.is_empty() || !prefix_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': prefix length must consist solely of ASCII digits"),
        ));
    }

    let prefix = prefix_str.parse::<u8>().map_err(|err| {
        ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': invalid prefix length ({err})"),
        )
    })?;

    let max_prefix = match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };

    if prefix > max_prefix {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': prefix /{prefix} exceeds /{max_prefix}"),
        ));
    }

    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDefaultsConfig {
    pub provider: String,
    pub default_model: String,
    #[serde(default)]
    pub classifier_model: Option<String>,
    #[serde(default)]
    pub fallback_models: Vec<String>,
    #[serde(default)]
    pub static_system_prefix: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    pub cache_mode: CacheMode,
    pub reasoning_sandwich: ReasoningSandwichConfig,
    pub failover: FailoverConfig,
}

impl Default for ModelDefaultsConfig {
    fn default() -> Self {
        Self {
            provider: "anthropic".to_owned(),
            default_model: "claude-sonnet-4-5".to_owned(),
            classifier_model: Some("claude-3-5-haiku-latest".to_owned()),
            fallback_models: Vec::new(),
            static_system_prefix: None,
            reasoning_effort: Some(ReasoningEffort::Medium),
            temperature: Some(0.2),
            max_tokens: Some(8192),
            timeout_ms: Some(120_000),
            cache_mode: CacheMode::Ephemeral,
            reasoning_sandwich: ReasoningSandwichConfig::default(),
            failover: FailoverConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasoningSandwichConfig {
    pub enabled: bool,
    pub planning: ReasoningEffort,
    pub execution: ReasoningEffort,
    pub verification: ReasoningEffort,
}

impl Default for ReasoningSandwichConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            planning: ReasoningEffort::High,
            execution: ReasoningEffort::Medium,
            verification: ReasoningEffort::High,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailoverConfig {
    pub cooldown_secs: u64,
    pub max_retries: usize,
}

impl Default for FailoverConfig {
    fn default() -> Self {
        Self {
            cooldown_secs: 60,
            max_retries: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioMetaConfig {
    pub id: String,
    pub topology: TopologyKind,
    pub default_role: String,
    pub verification_required: bool,
}

impl Default for ScenarioMetaConfig {
    fn default() -> Self {
        Self {
            id: "software-dev".to_owned(),
            topology: TopologyKind::Single,
            default_role: "worker".to_owned(),
            verification_required: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleBinding {
    pub executor: ExecutorKindTag,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub acp_template: Option<String>,
    pub acp_command: Option<String>,
    pub acp_args: Option<Vec<String>>,
    pub cli_command: Option<String>,
    pub cli_args: Vec<String>,
    pub adapter_name: Option<String>,
    pub env: BTreeMap<String, String>,
    pub visible_tools: Option<Vec<String>>,
    pub role_prompt: Option<String>,
    pub acp_permission_policy: Option<AcpPermissionPolicyConfig>,
    pub mcp_injection_mode: Option<AcpMcpInjectionMode>,
}

impl Default for RoleBinding {
    fn default() -> Self {
        Self {
            executor: ExecutorKindTag::Native,
            model: None,
            reasoning_effort: None,
            temperature: None,
            max_tokens: None,
            acp_template: None,
            acp_command: None,
            acp_args: None,
            cli_command: None,
            cli_args: Vec::new(),
            adapter_name: None,
            env: BTreeMap::new(),
            visible_tools: None,
            role_prompt: None,
            acp_permission_policy: None,
            mcp_injection_mode: None,
        }
    }
}

impl RoleBinding {
    /// Returns the explicit `acp_args` slice or an empty slice when unset.
    pub fn effective_acp_args(&self) -> &[String] {
        self.acp_args.as_deref().unwrap_or(&[])
    }

    /// Returns the effective ACP permission policy (`ApproveSafeOnly` when unset).
    pub fn effective_acp_permission_policy(&self) -> AcpPermissionPolicyConfig {
        self.acp_permission_policy.unwrap_or_default()
    }

    /// Returns the effective MCP injection mode (`AcpNative` when unset).
    pub fn effective_mcp_injection_mode(&self) -> AcpMcpInjectionMode {
        self.mcp_injection_mode.unwrap_or_default()
    }

    /// Resolves `acp_template` into concrete ACP command/args/adapter/env fields.
    /// Role-level values take precedence over template defaults.
    pub fn resolve_acp(&self, templates: &BTreeMap<String, AcpTemplate>) -> ProfileResult<Self> {
        let mut resolved = self.clone();
        let Some(template_name) = self.acp_template.as_deref() else {
            return Ok(resolved);
        };

        let tpl = templates.get(template_name).ok_or_else(|| {
            ProfileError::validation(
                "acp_template",
                format!("referenced ACP template '{template_name}' does not exist"),
            )
        })?;

        if resolved
            .adapter_name
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            resolved.adapter_name = Some(tpl.adapter_name.clone());
        }
        if resolved
            .acp_command
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            resolved.acp_command = Some(tpl.acp_command.clone());
        }
        if resolved.acp_args.is_none() {
            resolved.acp_args = Some(tpl.acp_args.clone());
        }
        if resolved.acp_permission_policy.is_none() {
            resolved.acp_permission_policy = tpl.acp_permission_policy;
        }
        if resolved.mcp_injection_mode.is_none() {
            resolved.mcp_injection_mode = tpl.mcp_injection_mode;
        }

        let mut merged_env = tpl.env.clone();
        for (k, v) in &self.env {
            merged_env.insert(k.clone(), v.clone());
        }
        resolved.env = merged_env;

        Ok(resolved)
    }

    pub fn to_executor_kind(
        &self,
        templates: &BTreeMap<String, AcpTemplate>,
    ) -> ProfileResult<ExecutorKind> {
        match self.executor {
            ExecutorKindTag::Native => Ok(ExecutorKind::Native),
            ExecutorKindTag::Acp => {
                let resolved = self.resolve_acp(templates)?;
                let cmd = resolved
                    .acp_command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ProfileError::validation(
                            "acp_command",
                            "acp executor requires a non-empty acp_command (directly or via acp_template)",
                        )
                    })?;
                let adapter = resolved
                    .adapter_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(cmd)
                    .to_owned();
                Ok(ExecutorKind::Acp { adapter })
            }
            ExecutorKindTag::GenericCli => {
                let command = self
                    .cli_command
                    .as_deref()
                    .or(self.acp_command.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ProfileError::validation(
                            "cli_command",
                            "generic_cli executor requires a non-empty cli_command",
                        )
                    })?
                    .to_owned();
                Ok(ExecutorKind::GenericCli { command })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AcpTemplate {
    pub adapter_name: String,
    pub acp_command: String,
    pub acp_args: Vec<String>,
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub supports_mcp_injection: bool,
    pub acp_permission_policy: Option<AcpPermissionPolicyConfig>,
    pub mcp_injection_mode: Option<AcpMcpInjectionMode>,
}

impl Default for AcpTemplate {
    fn default() -> Self {
        Self {
            adapter_name: String::new(),
            acp_command: String::new(),
            acp_args: Vec::new(),
            env: BTreeMap::new(),
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
        }
    }
}

impl AcpTemplate {
    pub fn pi_agent() -> Self {
        Self {
            adapter_name: "pi-acp".to_owned(),
            acp_command: "pi-acp".to_owned(),
            acp_args: Vec::new(),
            env: BTreeMap::new(),
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: Some(AcpMcpInjectionMode::Both),
        }
    }

    pub fn claude_code() -> Self {
        let mut env = BTreeMap::new();
        env.insert(
            "ANTHROPIC_API_KEY".to_owned(),
            "${ANTHROPIC_API_KEY:-}".to_owned(),
        );
        Self {
            adapter_name: "claude-agent-acp".to_owned(),
            acp_command: "npx".to_owned(),
            acp_args: vec![
                "-y".to_owned(),
                "@agentclientprotocol/claude-agent-acp".to_owned(),
            ],
            env,
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
        }
    }

    pub fn codex() -> Self {
        let mut env = BTreeMap::new();
        env.insert("OPENAI_API_KEY".to_owned(), "${OPENAI_API_KEY:-}".to_owned());
        Self {
            adapter_name: "codex-acp".to_owned(),
            acp_command: "npx".to_owned(),
            acp_args: vec!["-y".to_owned(), "@zed-industries/codex-acp".to_owned()],
            env,
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
        }
    }

    pub fn gemini_cli() -> Self {
        let mut env = BTreeMap::new();
        env.insert("GEMINI_API_KEY".to_owned(), "${GEMINI_API_KEY:-}".to_owned());
        Self {
            adapter_name: "gemini-cli".to_owned(),
            acp_command: "gemini-cli".to_owned(),
            acp_args: vec!["--acp".to_owned()],
            env,
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
        }
    }

    pub fn opencode() -> Self {
        Self {
            adapter_name: "opencode".to_owned(),
            acp_command: "opencode".to_owned(),
            acp_args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
        }
    }

    pub fn builtin_presets() -> BTreeMap<String, Self> {
        let mut map = BTreeMap::new();
        map.insert("pi_agent".to_owned(), Self::pi_agent());
        map.insert("claude_code".to_owned(), Self::claude_code());
        map.insert("codex".to_owned(), Self::codex());
        map.insert("gemini_cli".to_owned(), Self::gemini_cli());
        map.insert("opencode".to_owned(), Self::opencode());
        map
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsConfig {
    #[serde(default)]
    pub enabled: Vec<String>,
    pub disable_scaffolds: bool,
    pub max_stop_retries: usize,
    pub config: PluginConfigs,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            enabled: KNOWN_PLUGIN_IDS
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            disable_scaffolds: false,
            max_stop_retries: 3,
            config: PluginConfigs::default(),
        }
    }
}

impl PluginsConfig {
    /// Returns enabled plugin IDs in order, deduplicated, excluding scaffold plugins
    /// when `disable_scaffolds` is `true`.
    pub fn effective_enabled(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::with_capacity(self.enabled.len());
        for id in &self.enabled {
            if self.disable_scaffolds && SCAFFOLD_PLUGIN_IDS.contains(&id.as_str()) {
                continue;
            }
            if seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfigs {
    pub m01_exact_search: M01ExactSearchConfig,
    pub m02_progressive_skills: M02ProgressiveSkillsConfig,
    pub m03_deferred_tools: M03DeferredToolsConfig,
    pub m04_state_blackboard: M04StateBlackboardConfig,
    pub m05_context_hygiene: M05ContextHygieneConfig,
    pub m06_sandbox_isolation: M06SandboxIsolationConfig,
    pub m07_deterministic_verifier: M07DeterministicVerifierConfig,
    pub m08_clean_critic: M08CleanCriticConfig,
    pub m09_model_router: M09ModelRouterConfig,
    pub m10_safety_guard: M10SafetyGuardConfig,
    pub m11_multi_agent_orchestrator: M11MultiAgentOrchestratorConfig,
    pub m12_temporary_scaffolds: M12TemporaryScaffoldsConfig,
    #[serde(default)]
    pub m13_output_compressor: M13OutputCompressorConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M01ExactSearchConfig {
    pub rg_binary: String,
    pub default_mode: String,
    pub max_results: usize,
    pub ast_grep_binary: String,
    pub enable_ast_grep: bool,
}

impl Default for M01ExactSearchConfig {
    fn default() -> Self {
        Self {
            rg_binary: "rg".to_owned(),
            default_mode: "files_with_matches".to_owned(),
            max_results: 200,
            ast_grep_binary: "sg".to_owned(),
            enable_ast_grep: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M02ProgressiveSkillsConfig {
    #[serde(default)]
    pub skills_dirs: Vec<String>,
    #[serde(default)]
    pub agents_md_paths: Vec<String>,
    pub max_inline_skill_bytes: usize,
}

impl Default for M02ProgressiveSkillsConfig {
    fn default() -> Self {
        Self {
            skills_dirs: vec!["skills".to_owned(), ".agents/skills".to_owned()],
            agents_md_paths: vec!["AGENTS.md".to_owned(), "docs/AGENTS.md".to_owned()],
            max_inline_skill_bytes: 16_384,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M03DeferredToolsConfig {
    pub defer_by_default: bool,
    pub enable_codemode: bool,
    pub codemode_timeout_ms: u64,
}

impl Default for M03DeferredToolsConfig {
    fn default() -> Self {
        Self {
            defer_by_default: true,
            enable_codemode: true,
            codemode_timeout_ms: 15_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M04StateBlackboardConfig {
    pub backend: BlackboardBackend,
    pub top_k: usize,
    pub default_lease_secs: u64,
    #[serde(default)]
    pub auto_project_layers: Vec<String>,
}

impl Default for M04StateBlackboardConfig {
    fn default() -> Self {
        Self {
            backend: BlackboardBackend::JsonlGit,
            top_k: 32,
            default_lease_secs: 120,
            auto_project_layers: vec!["core".to_owned(), "working".to_owned()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M05ContextHygieneConfig {
    pub spill_threshold_bytes: usize,
    pub spill_dir: String,
    #[serde(default)]
    pub compaction_message_threshold: Option<usize>,
    pub compaction_keep_recent: usize,
    pub compaction_target_tokens: usize,
    pub pin_safety_rules: bool,
}

impl Default for M05ContextHygieneConfig {
    fn default() -> Self {
        Self {
            spill_threshold_bytes: 16_384,
            spill_dir: ".qioqio/spills".to_owned(),
            compaction_message_threshold: Some(40),
            compaction_keep_recent: 6,
            compaction_target_tokens: 4000,
            pin_safety_rules: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M06SandboxIsolationConfig {
    pub auto_provision: bool,
    pub worktree_base_branch: String,
    pub serial_merge_queue: bool,
    pub detect_write_conflicts: bool,
}

impl Default for M06SandboxIsolationConfig {
    fn default() -> Self {
        Self {
            auto_provision: true,
            worktree_base_branch: "HEAD".to_owned(),
            serial_merge_queue: true,
            detect_write_conflicts: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M07DeterministicVerifierConfig {
    #[serde(default)]
    pub post_tool_commands: Vec<String>,
    #[serde(default)]
    pub stop_verify_commands: Vec<String>,
    pub max_stop_retries: usize,
    pub fail_on_missing_verifier: bool,
    #[serde(default)]
    pub poc_replay_command: Option<String>,
}

impl Default for M07DeterministicVerifierConfig {
    fn default() -> Self {
        Self {
            post_tool_commands: Vec::new(),
            stop_verify_commands: Vec::new(),
            max_stop_retries: 3,
            fail_on_missing_verifier: false,
            poc_replay_command: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M08CleanCriticConfig {
    pub anonymize_author: bool,
    pub preserve_minority_dissent: bool,
    pub verify_citations: bool,
    #[serde(default)]
    pub rubric_weights: BTreeMap<String, f32>,
    pub min_pass_score: f32,
}

impl Default for M08CleanCriticConfig {
    fn default() -> Self {
        Self {
            anonymize_author: true,
            preserve_minority_dissent: true,
            verify_citations: true,
            rubric_weights: BTreeMap::new(),
            min_pass_score: 0.7,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M09ModelRouterConfig {
    pub enable_stage_routing: bool,
    pub enable_reasoning_sandwich: bool,
    pub failover_cooldown_secs: u64,
}

impl Default for M09ModelRouterConfig {
    fn default() -> Self {
        Self {
            enable_stage_routing: true,
            enable_reasoning_sandwich: true,
            failover_cooldown_secs: 60,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M10SafetyGuardConfig {
    pub fail_closed: bool,
    pub require_hitl_for_high_risk: bool,
    pub enable_ask_user: bool,
    pub redact_secrets_in_output: bool,
}

impl Default for M10SafetyGuardConfig {
    fn default() -> Self {
        Self {
            fail_closed: true,
            require_hitl_for_high_risk: true,
            enable_ask_user: true,
            redact_secrets_in_output: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M11MultiAgentOrchestratorConfig {
    pub default_topology: TopologyKind,
    pub adaptive_escalation: bool,
    pub max_debate_rounds: usize,
    pub max_concurrent_workers: usize,
    pub allow_mixed_acp_native: bool,
}

impl Default for M11MultiAgentOrchestratorConfig {
    fn default() -> Self {
        Self {
            default_topology: TopologyKind::Single,
            adaptive_escalation: true,
            max_debate_rounds: 2,
            max_concurrent_workers: 4,
            allow_mixed_acp_native: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M12TemporaryScaffoldsConfig {
    pub loop_detection_enabled: bool,
    pub loop_window: usize,
    pub reflector_enabled: bool,
    pub pre_completion_checklist_enabled: bool,
    pub introduced_at: String,
    pub expires_at: String,
    pub rationale: String,
}

impl Default for M12TemporaryScaffoldsConfig {
    fn default() -> Self {
        Self {
            loop_detection_enabled: true,
            loop_window: 6,
            reflector_enabled: true,
            pre_completion_checklist_enabled: true,
            introduced_at: "2026-11-26".to_owned(),
            expires_at: "2027-02-24".to_owned(),
            rationale: "90-day scaffold for loop detection, reflection, and pre-completion checklist"
                .to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct M13OutputCompressorConfig {
    pub enable_dehydrator: bool,
    pub enable_rtk_bridge: bool,
    pub enable_fingerprint_dedup: bool,
    pub terse_worker_mode: bool,
    pub slot_clock_enabled: bool,
    pub min_compress_bytes: usize,
    pub min_spill_bytes: usize,
    pub spill_dir: String,
}

impl Default for M13OutputCompressorConfig {
    fn default() -> Self {
        Self {
            enable_dehydrator: true,
            enable_rtk_bridge: false,
            enable_fingerprint_dedup: true,
            terse_worker_mode: false,
            slot_clock_enabled: true,
            min_compress_bytes: 128,
            min_spill_bytes: 4096,
            spill_dir: ".qioqio/spills".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetProfileConfig {
    pub max_steps: usize,
    pub max_tokens: u64,
    pub max_wall_secs: u64,
}

impl Default for BudgetProfileConfig {
    fn default() -> Self {
        let core = BudgetLimits::default();
        Self {
            max_steps: core.max_steps,
            max_tokens: core.max_tokens,
            max_wall_secs: core.max_wall_secs,
        }
    }
}

impl BudgetProfileConfig {
    pub fn to_budget_limits(self) -> BudgetLimits {
        BudgetLimits {
            max_steps: self.max_steps,
            max_tokens: self.max_tokens,
            max_wall_secs: self.max_wall_secs,
        }
    }
}

impl From<BudgetLimits> for BudgetProfileConfig {
    fn from(value: BudgetLimits) -> Self {
        Self {
            max_steps: value.max_steps,
            max_tokens: value.max_tokens,
            max_wall_secs: value.max_wall_secs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SafetyConfig {
    pub fail_closed: bool,
    pub network_mode: NetworkPolicy,
    #[serde(default)]
    pub allowed_cidrs: Vec<String>,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub denied_paths: Vec<String>,
    #[serde(default)]
    pub denied_commands: Vec<String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    pub budget: BudgetProfileConfig,
    #[serde(default)]
    pub hitl_required_actions: Vec<String>,
    #[serde(default)]
    pub pinned_constraints: Vec<String>,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            fail_closed: true,
            network_mode: NetworkPolicy::Offline,
            allowed_cidrs: Vec::new(),
            allowed_domains: Vec::new(),
            allowed_paths: vec![".".to_owned()],
            denied_paths: default_denied_paths(),
            denied_commands: Vec::new(),
            env_allowlist: default_env_allowlist(),
            budget: BudgetProfileConfig::default(),
            hitl_required_actions: Vec::new(),
            pinned_constraints: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    #[serde(deserialize_with = "deserialize_sandbox_kind")]
    pub kind: SandboxKind,
    #[serde(default)]
    pub writable_paths: Vec<String>,
    #[serde(default)]
    pub denied_paths: Vec<String>,
    pub network_allowed: bool,
    #[serde(default)]
    pub docker_image: Option<String>,
    pub forbid_docker_sock: bool,
    pub read_only_rootfs: bool,
    #[serde(default)]
    pub cpu_limit: Option<f32>,
    #[serde(default)]
    pub memory_limit_mb: Option<u64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    pub worktree_auto_merge: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            kind: SandboxKind::Local,
            writable_paths: vec![".".to_owned()],
            denied_paths: default_denied_paths(),
            network_allowed: false,
            docker_image: None,
            forbid_docker_sock: true,
            read_only_rootfs: false,
            cpu_limit: None,
            memory_limit_mb: None,
            env: BTreeMap::new(),
            env_allowlist: default_env_allowlist(),
            worktree_auto_merge: true,
        }
    }
}

impl SandboxConfig {
    pub fn to_sandbox_spec(&self, workspace_root: impl Into<PathBuf>) -> SandboxSpec {
        let root = workspace_root.into();
        let writable_paths = self
            .writable_paths
            .iter()
            .map(|p| {
                if p == "." {
                    root.clone()
                } else {
                    PathBuf::from(p)
                }
            })
            .collect();
        let denied_paths = self.denied_paths.iter().map(PathBuf::from).collect();

        SandboxSpec {
            kind: self.kind,
            workspace_root: root,
            writable_paths,
            denied_paths,
            network_allowed: self.network_allowed,
            docker_image: self.docker_image.clone(),
            env: self.env.clone(),
            env_allowlist: self.env_allowlist.clone(),
            read_only_rootfs: self.read_only_rootfs,
            cpu_limit: self.cpu_limit,
            memory_limit_mb: self.memory_limit_mb,
        }
    }
}

/// Auxiliary user-level UI/UX/Auth configuration sections extracted from
/// `[ui]`, `[ux]`, and `[auth]` top-level TOML tables prior to `ProfileConfig`
/// deserialization (preserving `#[serde(deny_unknown_fields)]` on `ProfileConfig`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserAuxConfig {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub default_ui: Option<String>,
    #[serde(default)]
    pub bell_on_idle: Option<bool>,
    #[serde(default)]
    pub hud_enabled: Option<bool>,
    #[serde(default)]
    pub recent_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<toml::Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ux: Option<toml::Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<toml::Table>,
}
