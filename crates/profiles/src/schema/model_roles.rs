use std::collections::BTreeMap;

use qioqio_core::{CacheMode, ExecutorKind, ExecutorKindTag, ReasoningEffort};
use serde::{Deserialize, Serialize};

use crate::error::{ProfileError, ProfileResult};

use super::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, ModelInferenceOverride, TopologyKind,
};


fn default_true() -> bool {
    true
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
    /// Per-response output cap. `None` (or `0`) hands the decision to the transport's
    /// adaptive output-ceiling manager; a positive integer pins it.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Total input window in tokens; feeds the pre-send headroom clamp. `None` = unknown
    /// until learned from a `context_length_exceeded` rejection.
    #[serde(default)]
    pub context_window: Option<u64>,
    /// Compact context when the estimated input exceeds this token budget.
    #[serde(default)]
    pub compaction_token_threshold: Option<u64>,
    /// Dynamically append a compact `<harness_hud ... />` summary to the trailing
    /// message of each outgoing LLM request (never mutating `static_system_prefix`).
    #[serde(default = "default_true")]
    pub harness_hud_enabled: bool,
    pub cache_mode: CacheMode,
    pub reasoning_sandwich: ReasoningSandwichConfig,
    pub failover: FailoverConfig,
    /// Data-driven per-model inference overrides (per-role effort, floor, gateway thinking mode,
    /// and `ReasoningPhaseGuard` thresholds).
    #[serde(default)]
    pub model_overrides: Vec<ModelInferenceOverride>,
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
            max_tokens: None,
            timeout_ms: Some(120_000),
            context_window: None,
            compaction_token_threshold: None,
            harness_hud_enabled: true,
            cache_mode: CacheMode::Ephemeral,
            reasoning_sandwich: ReasoningSandwichConfig::default(),
            failover: FailoverConfig::default(),
            model_overrides: Vec::new(),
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

/// Operating mode for natural-language and structured refusal detection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalDetectorModeConfig {
    Off,
    HardOnly,
    HeuristicOnly,
    JudgeOnly,
    #[default]
    Hybrid,
}

/// Behavior when every eligible retry and fallback model still refuses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalExhaustedActionConfig {
    #[default]
    ReturnLast,
    Error,
}

/// Declarative configuration for refusal detection, same-model retry, and cross-model degradation.
///
/// Degradation is strictly stateless across requests: subsequent new requests always try the
/// primary model first again unless it fails again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RefusalFailoverConfig {
    pub enabled: bool,
    pub detector_mode: RefusalDetectorModeConfig,
    pub same_model_retries: u32,
    pub retry_hard_refusal: bool,
    pub retry_temperature_bump: f32,
    pub max_candidate_chars: usize,
    pub min_judge_confidence: f32,
    pub judge_timeout_secs: u64,
    pub judge_max_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_model: Option<String>,
    pub detect_empty_stop: bool,
    pub on_exhausted: RefusalExhaustedActionConfig,
    #[serde(default)]
    pub fallback_models: Vec<String>,
    #[serde(default)]
    pub extra_signal_cues: Vec<String>,
}

impl Default for RefusalFailoverConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            detector_mode: RefusalDetectorModeConfig::Hybrid,
            same_model_retries: 1,
            retry_hard_refusal: false,
            retry_temperature_bump: 0.1,
            max_candidate_chars: 2_400,
            min_judge_confidence: 0.80,
            judge_timeout_secs: 6,
            judge_max_tokens: 1_200,
            judge_model: None,
            detect_empty_stop: false,
            on_exhausted: RefusalExhaustedActionConfig::ReturnLast,
            fallback_models: Vec::new(),
            extra_signal_cues: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailoverConfig {
    pub cooldown_secs: u64,
    pub max_retries: usize,
    #[serde(default)]
    pub refusal: RefusalFailoverConfig,
}

impl Default for FailoverConfig {
    fn default() -> Self {
        Self {
            cooldown_secs: 60,
            max_retries: 3,
            refusal: RefusalFailoverConfig::default(),
        }
    }
}

/// Top-level execution driver topology for a scenario profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    /// Persistent conversational loop (`SessionDriver`) with `M05` sliding compaction.
    #[default]
    Session,
    /// Pure Rust IoC state machine (`FrontierDriver`) driving stateless cold workers over `M14`.
    Frontier,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioMetaConfig {
    pub id: String,
    pub topology: TopologyKind,
    pub default_role: String,
    pub verification_required: bool,
    #[serde(default)]
    pub driver: DriverKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable_artifact_path: Option<String>,
}

impl Default for ScenarioMetaConfig {
    fn default() -> Self {
        Self {
            id: "software-dev".to_owned(),
            topology: TopologyKind::Single,
            default_role: "worker".to_owned(),
            verification_required: true,
            driver: DriverKind::Session,
            deliverable_artifact_path: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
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
    /// Opt-in Zed-style persistent ACP session (keeps the adapter subprocess
    /// and `sessionId` alive across `execute()` calls). Role-level value wins
    /// over the referenced `acp_template` default; complements the
    /// `QIOQIO_ACP_PERSISTENT_SESSION` env toggle from C1.
    pub persistent_session: Option<bool>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RoleBindingWire {
    executor: String,
    model: Option<String>,
    reasoning_effort: Option<ReasoningEffort>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    acp_template: Option<String>,
    acp_command: Option<String>,
    acp_args: Option<Vec<String>>,
    cli_command: Option<String>,
    cli_args: Vec<String>,
    adapter_name: Option<String>,
    env: BTreeMap<String, String>,
    visible_tools: Option<Vec<String>>,
    role_prompt: Option<String>,
    acp_permission_policy: Option<AcpPermissionPolicyConfig>,
    mcp_injection_mode: Option<AcpMcpInjectionMode>,
    persistent_session: Option<bool>,
}

impl Default for RoleBindingWire {
    fn default() -> Self {
        Self {
            executor: "native".to_owned(),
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
            persistent_session: None,
        }
    }
}

fn parse_role_executor_spec(raw: &str) -> Result<(ExecutorKindTag, Option<String>), String> {
    let trimmed = raw.trim();
    match trimmed {
        "native" => Ok((ExecutorKindTag::Native, None)),
        "acp" => Ok((ExecutorKindTag::Acp, None)),
        "generic_cli" => Ok((ExecutorKindTag::GenericCli, None)),
        other => {
            if let Some(rest) = other
                .strip_prefix("acp:")
                .or_else(|| other.strip_prefix("ACP:"))
            {
                let tpl = rest.trim();
                if tpl.is_empty() {
                    return Err(
                        "invalid executor shorthand 'acp:': expected non-empty template name after 'acp:'"
                            .to_owned(),
                    );
                }
                Ok((ExecutorKindTag::Acp, Some(tpl.to_owned())))
            } else {
                Err(format!(
                    "unknown variant `{other}`, expected one of `native`, `acp`, `acp:<template>`, `generic_cli`"
                ))
            }
        }
    }
}

impl<'de> Deserialize<'de> for RoleBinding {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = RoleBindingWire::deserialize(deserializer)?;
        let (executor, shorthand_template) =
            parse_role_executor_spec(&wire.executor).map_err(serde::de::Error::custom)?;
        let explicit_template = wire
            .acp_template
            .filter(|t| !t.trim().is_empty());
        Ok(Self {
            executor,
            model: wire.model,
            reasoning_effort: wire.reasoning_effort,
            temperature: wire.temperature,
            max_tokens: wire.max_tokens,
            acp_template: explicit_template.or(shorthand_template),
            acp_command: wire.acp_command,
            acp_args: wire.acp_args,
            cli_command: wire.cli_command,
            cli_args: wire.cli_args,
            adapter_name: wire.adapter_name,
            env: wire.env,
            visible_tools: wire.visible_tools,
            role_prompt: wire.role_prompt,
            acp_permission_policy: wire.acp_permission_policy,
            mcp_injection_mode: wire.mcp_injection_mode,
            persistent_session: wire.persistent_session,
        })
    }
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
            persistent_session: None,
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

    /// Returns the effective persistent-session opt-in (`false` when unset
    /// anywhere — persistence is strictly opt-in).
    pub fn effective_persistent_session(&self) -> bool {
        self.persistent_session.unwrap_or(false)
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
        if resolved.persistent_session.is_none() {
            resolved.persistent_session = tpl.persistent_session;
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
    /// Template-level default for the persistent ACP session opt-in; the
    /// role-level `persistent_session` (when set) wins during `resolve_acp`.
    pub persistent_session: Option<bool>,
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
            persistent_session: None,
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
            persistent_session: None,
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
            persistent_session: None,
        }
    }

    pub fn codex() -> Self {
        let mut env = BTreeMap::new();
        env.insert("OPENAI_API_KEY".to_owned(), "${OPENAI_API_KEY:-}".to_owned());
        Self {
            adapter_name: "codex-acp".to_owned(),
            acp_command: "npx".to_owned(),
            acp_args: vec!["-y".to_owned(), "@agentclientprotocol/codex-acp".to_owned()],
            env,
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
            persistent_session: None,
        }
    }

    pub fn antigravity() -> Self {
        Self {
            adapter_name: "antigravity-acp".to_owned(),
            acp_command: "agy".to_owned(),
            acp_args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
            persistent_session: None,
        }
    }

    pub fn zcode() -> Self {
        Self {
            adapter_name: "zcode-acp".to_owned(),
            acp_command: "zcode-acp-server".to_owned(),
            acp_args: Vec::new(),
            env: BTreeMap::new(),
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
            persistent_session: None,
        }
    }

    pub fn codebuddy() -> Self {
        Self {
            adapter_name: "codebuddy-acp".to_owned(),
            acp_command: "codebuddy".to_owned(),
            acp_args: vec!["--acp".to_owned()],
            env: BTreeMap::new(),
            supports_mcp_injection: true,
            acp_permission_policy: None,
            mcp_injection_mode: None,
            persistent_session: None,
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
            persistent_session: None,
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
            persistent_session: None,
        }
    }

    pub fn builtin_presets() -> BTreeMap<String, Self> {
        let mut map = BTreeMap::new();
        map.insert("pi_agent".to_owned(), Self::pi_agent());
        map.insert("claude_code".to_owned(), Self::claude_code());
        map.insert("codex".to_owned(), Self::codex());
        map.insert("antigravity".to_owned(), Self::antigravity());
        map.insert("zcode".to_owned(), Self::zcode());
        map.insert("codebuddy".to_owned(), Self::codebuddy());
        map.insert("gemini_cli".to_owned(), Self::gemini_cli());
        map.insert("opencode".to_owned(), Self::opencode());
        map
    }
}
