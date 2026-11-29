//! 4-layer declarative TOML profile loader with deep-merge and `$unset` deletion.
//!
//! # Layering Order
//! Layers are merged sequentially over `toml::Table` (`Map<String, toml::Value>`):
//! 1. **Core Defaults** (`CORE_DEFAULTS_TOML`, embedded)
//! 2. **Model Profile** (e.g. `profiles/models/claude.toml`)
//! 3. **Scenario Bundle** (e.g. `profiles/scenarios/pentest-ctf.toml`)
//! 4. **CLI Override** (optional TOML overlay file + structured `CliOverrides`)
//!
//! # `$unset` Deletion Syntax
//! Two complementary `$unset` syntaxes are supported at every layer:
//! 1. **Inline Sentinel**:
//!    ```toml
//!    [model]
//!    temperature = "$unset"
//!    ```
//!    Removes `model.temperature` from the merged base table. Removing a non-existent key is a
//!    safe, idempotent no-op, and a later layer may re-add the key.
//! 2. **Directive List / String** (`"$unset" = ["key1", "nested.key2", ...]` or `"$unset" = "key1"`):
//!    (Note: in TOML syntax, keys starting with `$` must be quoted.)
//!    ```toml
//!    "$unset" = ["roles.reviewer", "plugins.enabled[m12_temporary_scaffolds]"]
//!    ```
//!    Within any single overlay table, `"$unset"` directives are evaluated **first**, before merging
//!    the remaining keys in that table (so `"$unset" = ["roles"]` alongside `[roles.custom]` clears
//!    inherited roles and keeps only `roles.custom`).
//!
//! # Array Element Subtraction
//! Elements can be removed from inherited arrays (such as `plugins.enabled`) either via:
//! - **Bracket selector** in `$unset`: `"plugins.enabled[m12_temporary_scaffolds]"`
//! - **Table-over-array patch**:
//!   ```toml
//!   [plugins.enabled]
//!   "$unset" = ["m12_temporary_scaffolds"]
//!   "$append" = ["m08_clean_critic"]
//!   ```

use std::path::{Path, PathBuf};

use qioqio_core::SandboxKind;
use tracing::{debug, trace};

use crate::error::{ProfileError, ProfileResult};
use crate::schema::{ProfileConfig, TopologyKind, UserAuxConfig};

pub const UNSET_SENTINEL: &str = "$unset";
pub const APPEND_DIRECTIVE: &str = "$append";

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
max_tokens = 8192
timeout_ms = 120000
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
acp_args = ["-y", "@zed-industries/codex-acp"]
supports_mcp_injection = true

[acp_templates.codex.env]
OPENAI_API_KEY = "${OPENAI_API_KEY:-}"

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
compaction_message_threshold = 40
compaction_keep_recent = 6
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
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileSource {
    Path(PathBuf),
    Inline { name: String, content: String },
}

impl ProfileSource {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::Path(path.into())
    }

    pub fn inline(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self::Inline {
            name: name.into(),
            content: content.into(),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Path(p) => p.display().to_string(),
            Self::Inline { name, .. } => name.clone(),
        }
    }

    fn parse_table(&self) -> ProfileResult<toml::Table> {
        let raw = match self {
            Self::Path(path) => std::fs::read_to_string(path)
                .map_err(|err| ProfileError::read_file(path, err))?,
            Self::Inline { content, .. } => content.clone(),
        };
        toml::from_str::<toml::Table>(&raw)
            .map_err(|err| ProfileError::toml_parse(self.label(), err))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CliOp {
    Set { key: String, value: toml::Value },
    Unset { path: String },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliOverrides {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub sandbox: Option<SandboxKind>,
    pub topology: Option<TopologyKind>,
    pub max_steps: Option<usize>,
    pub max_tokens: Option<u64>,
    pub max_wall_secs: Option<u64>,
    pub disable_scaffolds: Option<bool>,
    pub ops: Vec<CliOp>,
}

impl CliOverrides {
    pub fn is_empty(&self) -> bool {
        self.model.is_none()
            && self.provider.is_none()
            && self.sandbox.is_none()
            && self.topology.is_none()
            && self.max_steps.is_none()
            && self.max_tokens.is_none()
            && self.max_wall_secs.is_none()
            && self.disable_scaffolds.is_none()
            && self.ops.is_empty()
    }

    /// Appends a sequential key-value set operation.
    pub fn set(&mut self, key: impl Into<String>, value: toml::Value) {
        self.ops.push(CliOp::Set {
            key: key.into(),
            value,
        });
    }

    /// Appends a sequential `$unset` path operation.
    pub fn unset(&mut self, path: impl Into<String>) -> ProfileResult<()> {
        let raw = path.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ProfileError::invalid_unset(raw, "empty $unset path"));
        }
        self.ops.push(CliOp::Unset {
            path: trimmed.to_owned(),
        });
        Ok(())
    }

    /// Parses a CLI override expression such as:
    /// - `model.default_model=gpt-5`
    /// - `plugins.disable_scaffolds=true`
    /// - `safety.budget.max_steps=100`
    /// - `model.temperature=$unset`
    /// - `$unset=roles.reviewer`
    pub fn apply_expr(&mut self, expr: &str) -> ProfileResult<()> {
        let Some((raw_key, raw_val)) = expr.split_once('=') else {
            return Err(ProfileError::invalid_override(
                expr,
                "expected 'key=value' or 'key=$unset'",
            ));
        };

        let key = raw_key.trim();
        let val = raw_val.trim();

        if key.is_empty() {
            return Err(ProfileError::invalid_override(expr, "empty key before '='"));
        }

        if key == UNSET_SENTINEL {
            if val.is_empty() {
                return Err(ProfileError::invalid_override(
                    expr,
                    "empty path for $unset",
                ));
            }
            self.ops.push(CliOp::Unset {
                path: val.to_owned(),
            });
            return Ok(());
        }

        if val == UNSET_SENTINEL {
            self.ops.push(CliOp::Unset {
                path: key.to_owned(),
            });
            return Ok(());
        }

        let parsed = parse_cli_value(expr, val)?;
        self.ops.push(CliOp::Set {
            key: key.to_owned(),
            value: parsed,
        });
        Ok(())
    }

    pub fn from_exprs(sets: &[String], unsets: &[String]) -> ProfileResult<Self> {
        let mut out = Self::default();
        for expr in sets {
            out.apply_expr(expr)?;
        }
        for path in unsets {
            out.unset(path)?;
        }
        Ok(out)
    }

    fn shortcut_table(&self) -> ProfileResult<toml::Table> {
        let mut root = toml::Table::new();

        if let Some(model) = &self.model {
            insert_dotted_value(
                &mut root,
                "model.default_model",
                toml::Value::String(model.clone()),
            )?;
        }

        if let Some(provider) = &self.provider {
            insert_dotted_value(
                &mut root,
                "model.provider",
                toml::Value::String(provider.clone()),
            )?;
        }

        if let Some(sandbox) = self.sandbox {
            let kind_str = match sandbox {
                SandboxKind::Local => "local",
                SandboxKind::GitWorktree => "git_worktree",
                SandboxKind::Docker => "docker",
            };
            insert_dotted_value(
                &mut root,
                "sandbox.kind",
                toml::Value::String(kind_str.to_owned()),
            )?;
        }

        if let Some(topology) = self.topology {
            let topo_str = match topology {
                TopologyKind::Single => "single",
                TopologyKind::OrchestratorWorker => "orchestrator_worker",
                TopologyKind::BlackboardSwarm => "blackboard_swarm",
                TopologyKind::GroupDebate => "group_debate",
            };
            insert_dotted_value(
                &mut root,
                "scenario.topology",
                toml::Value::String(topo_str.to_owned()),
            )?;
            insert_dotted_value(
                &mut root,
                "plugins.config.m11_multi_agent_orchestrator.default_topology",
                toml::Value::String(topo_str.to_owned()),
            )?;
        }

        if let Some(max_steps) = self.max_steps {
            let steps = i64::try_from(max_steps).map_err(|_| {
                ProfileError::invalid_override(
                    format!("max_steps={max_steps}"),
                    "value exceeds i64::MAX",
                )
            })?;
            insert_dotted_value(&mut root, "safety.budget.max_steps", toml::Value::Integer(steps))?;
        }

        if let Some(max_tokens) = self.max_tokens {
            let tokens = i64::try_from(max_tokens).map_err(|_| {
                ProfileError::invalid_override(
                    format!("max_tokens={max_tokens}"),
                    "value exceeds i64::MAX",
                )
            })?;
            insert_dotted_value(
                &mut root,
                "safety.budget.max_tokens",
                toml::Value::Integer(tokens),
            )?;
        }

        if let Some(max_wall_secs) = self.max_wall_secs {
            let secs = i64::try_from(max_wall_secs).map_err(|_| {
                ProfileError::invalid_override(
                    format!("max_wall_secs={max_wall_secs}"),
                    "value exceeds i64::MAX",
                )
            })?;
            insert_dotted_value(
                &mut root,
                "safety.budget.max_wall_secs",
                toml::Value::Integer(secs),
            )?;
        }

        if let Some(disable_scaffolds) = self.disable_scaffolds {
            insert_dotted_value(
                &mut root,
                "plugins.disable_scaffolds",
                toml::Value::Boolean(disable_scaffolds),
            )?;
        }

        Ok(root)
    }

    /// Applies structured shortcuts and sequential `ops` directly onto `base` in order.
    pub fn apply_to_table(&self, base: &mut toml::Table) -> ProfileResult<()> {
        let shortcuts = self.shortcut_table()?;
        if !shortcuts.is_empty() {
            deep_merge_toml(base, &shortcuts)?;
        }

        for op in &self.ops {
            match op {
                CliOp::Set { key, value } => {
                    let mut overlay = toml::Table::new();
                    insert_dotted_value(&mut overlay, key, value.clone())?;
                    deep_merge_toml(base, &overlay)?;
                }
                CliOp::Unset { path } => {
                    let mut overlay = toml::Table::new();
                    overlay.insert(
                        UNSET_SENTINEL.to_owned(),
                        toml::Value::Array(vec![toml::Value::String(path.clone())]),
                    );
                    deep_merge_toml(base, &overlay)?;
                }
            }
        }

        Ok(())
    }

    /// Materializes overrides as a single TOML overlay table while respecting sequential `ops`
    /// precedence (later `Unset` clears earlier `Set`; later `Set` supersedes earlier `Unset`).
    pub fn to_toml_table(&self) -> ProfileResult<toml::Table> {
        let mut root = self.shortcut_table()?;
        let mut unset_paths: Vec<String> = Vec::new();

        for op in &self.ops {
            match op {
                CliOp::Set { key, value } => {
                    unset_paths.retain(|p| p != key);
                    insert_dotted_value(&mut root, key, value.clone())?;
                }
                CliOp::Unset { path } => {
                    apply_unset_path(&mut root, path, "")?;
                    if !path.contains('[') {
                        prune_empty_tables_along_path(&mut root, path);
                        let prefix_dot = format!("{path}.");
                        unset_paths.retain(|p| p != path && !p.starts_with(&prefix_dot));
                    }
                    if !unset_paths.contains(path) {
                        unset_paths.push(path.clone());
                    }
                }
            }
        }

        if !unset_paths.is_empty() {
            let arr = unset_paths
                .into_iter()
                .map(toml::Value::String)
                .collect();
            root.insert(UNSET_SENTINEL.to_owned(), toml::Value::Array(arr));
        }

        Ok(root)
    }
}

fn parse_cli_value(expr: &str, raw_val: &str) -> ProfileResult<toml::Value> {
    if raw_val.is_empty() {
        return Ok(toml::Value::String(String::new()));
    }

    let candidate = format!("v = {raw_val}");
    if let Ok(mut table) = toml::from_str::<toml::Table>(&candidate)
        && let Some(val) = table.remove("v")
    {
        return Ok(val);
    }

    if raw_val.starts_with('[')
        || raw_val.starts_with('{')
        || raw_val.starts_with('"')
        || raw_val.starts_with('\'')
    {
        return Err(ProfileError::invalid_override(
            expr,
            format!("malformed TOML value '{raw_val}'"),
        ));
    }

    Ok(toml::Value::String(raw_val.to_owned()))
}

fn insert_dotted_value(
    root: &mut toml::Table,
    dotted_key: &str,
    value: toml::Value,
) -> ProfileResult<()> {
    let segments: Vec<&str> = dotted_key.split('.').collect();
    if segments.is_empty() || segments.iter().any(|s| s.is_empty()) {
        return Err(ProfileError::invalid_override(
            dotted_key,
            "override key must not contain empty segments",
        ));
    }

    let mut current = root;
    for seg in &segments[..segments.len() - 1] {
        let entry = current
            .entry((*seg).to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !entry.is_table() {
            *entry = toml::Value::Table(toml::Table::new());
        }
        let Some(next_table) = entry.as_table_mut() else {
            return Err(ProfileError::invalid_override(
                dotted_key,
                format!("segment '{seg}' is not a table"),
            ));
        };
        current = next_table;
    }

    let leaf = segments[segments.len() - 1];
    current.insert(leaf.to_owned(), value);
    Ok(())
}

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

/// Resolution helper for `$QIOQIO_HOME` (default `~/.qioqio/`).
pub struct QioqioHome;

impl QioqioHome {
    pub fn resolve(override_dir: Option<&Path>) -> PathBuf {
        Self::resolve_with(
            override_dir,
            std::env::var_os("QIOQIO_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
            std::env::var_os("USERPROFILE").as_deref(),
        )
    }

    pub fn resolve_with(
        override_dir: Option<&Path>,
        qioqio_home_env: Option<&std::ffi::OsStr>,
        home_env: Option<&std::ffi::OsStr>,
        userprofile_env: Option<&std::ffi::OsStr>,
    ) -> PathBuf {
        if let Some(dir) = override_dir
            && !dir.as_os_str().is_empty()
            && dir.to_str().is_none_or(|s| !s.trim().is_empty())
        {
            return dir.to_path_buf();
        }
        if let Some(path) = non_empty_env_path(qioqio_home_env) {
            return path;
        }
        if let Some(home) = non_empty_env_path(home_env) {
            return home.join(".qioqio");
        }
        if let Some(up) = non_empty_env_path(userprofile_env) {
            return up.join(".qioqio");
        }
        PathBuf::from(".qioqio")
    }

    pub fn config_path(home_dir: &Path) -> PathBuf {
        home_dir.join("config.toml")
    }

    pub fn credentials_path(home_dir: &Path) -> PathBuf {
        home_dir.join("credentials.toml")
    }
}

fn non_empty_env_path(val: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let os = val?;
    if os.is_empty() {
        return None;
    }
    if let Some(s) = os.to_str()
        && s.trim().is_empty()
    {
        return None;
    }
    Some(PathBuf::from(os))
}

/// Extracts auxiliary `[ui]`, `[ux]`, and `[auth]` TOML tables from a merged root table
/// before `ProfileConfig` deserialization.
///
/// Only removes `"ui"`, `"ux"`, or `"auth"` when the entry is a TOML table so non-table
/// malformed keys or unknown top-level keys still fail `ProfileConfig`'s `deny_unknown_fields`.
pub fn extract_user_aux_config(table: &mut toml::Table) -> UserAuxConfig {
    let ui = take_if_table(table, "ui");
    let ux = take_if_table(table, "ux");
    let auth = take_if_table(table, "auth");

    let language = lookup_str(ui.as_ref(), "language")
        .or_else(|| lookup_str(ux.as_ref(), "language"));
    let default_ui = lookup_str(ui.as_ref(), "default_ui")
        .or_else(|| lookup_str(ux.as_ref(), "default_ui"));
    let bell_on_idle = lookup_bool(ux.as_ref(), "bell_on_idle")
        .or_else(|| lookup_bool(ui.as_ref(), "bell_on_idle"));
    let hud_enabled = lookup_bool(ux.as_ref(), "hud_enabled")
        .or_else(|| lookup_bool(ui.as_ref(), "hud_enabled"));
    let recent_models = lookup_string_vec(ux.as_ref(), "recent_models")
        .or_else(|| lookup_string_vec(ui.as_ref(), "recent_models"))
        .unwrap_or_default();

    UserAuxConfig {
        language,
        default_ui,
        bell_on_idle,
        hud_enabled,
        recent_models,
        ui,
        ux,
        auth,
    }
}

fn take_if_table(table: &mut toml::Table, key: &str) -> Option<toml::Table> {
    if table.get(key).is_some_and(toml::Value::is_table)
        && let Some(toml::Value::Table(sub)) = table.remove(key)
    {
        return Some(sub);
    }
    None
}

fn lookup_str(table: Option<&toml::Table>, key: &str) -> Option<String> {
    table?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn lookup_bool(table: Option<&toml::Table>, key: &str) -> Option<bool> {
    table?.get(key)?.as_bool()
}

fn lookup_string_vec(table: Option<&toml::Table>, key: &str) -> Option<Vec<String>> {
    let arr = table?.get(key)?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_owned)
            .collect(),
    )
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

/// Deep-merges `overlay` onto `base`, processing `$unset` directives first at each table level.
pub fn deep_merge_toml(base: &mut toml::Table, overlay: &toml::Table) -> ProfileResult<()> {
    deep_merge_table_with_prefix(base, overlay, "")
}

fn deep_merge_table_with_prefix(
    base: &mut toml::Table,
    overlay: &toml::Table,
    prefix: &str,
) -> ProfileResult<()> {
    // 1. Process `"$unset"` directives in this overlay table BEFORE merging remaining keys.
    if let Some(unset_val) = overlay.get(UNSET_SENTINEL) {
        apply_unset_directive(base, unset_val, prefix)?;
    }

    // 2. Merge all non-directive keys in deterministic order.
    for (key, value) in overlay {
        if key == UNSET_SENTINEL {
            continue;
        }
        let child_path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };

        if is_unset_sentinel(value) {
            trace!(path = %child_path, "removing key via inline $unset sentinel");
            base.remove(key);
            continue;
        }

        if let Some(toml::Value::Array(base_arr)) = base.get_mut(key)
            && let toml::Value::Table(patch_table) = value
            && is_array_patch_table(patch_table, &child_path)?
        {
            apply_array_patch(base_arr, patch_table, &child_path)?;
            continue;
        }

        if !base.contains_key(key)
            && let toml::Value::Table(patch_table) = value
            && is_array_patch_table(patch_table, &child_path)?
        {
            // Table-over-missing-array patch: validate $unset type even when the base key is
            // absent, and apply $append if present.
            let mut arr = Vec::new();
            apply_array_patch(&mut arr, patch_table, &child_path)?;
            if patch_table.contains_key(APPEND_DIRECTIVE) {
                base.insert(key.clone(), toml::Value::Array(arr));
            }
            continue;
        }

        match value {
            toml::Value::Table(overlay_sub) => {
                if let Some(toml::Value::Table(base_sub)) = base.get_mut(key) {
                    deep_merge_table_with_prefix(base_sub, overlay_sub, &child_path)?;
                } else {
                    let mut new_sub = toml::Table::new();
                    deep_merge_table_with_prefix(&mut new_sub, overlay_sub, &child_path)?;
                    base.insert(key.clone(), toml::Value::Table(new_sub));
                }
            }
            toml::Value::Array(overlay_arr) => {
                let mut cloned = toml::Value::Array(overlay_arr.clone());
                strip_unset_sentinels(&mut cloned);
                base.insert(key.clone(), cloned);
            }
            scalar => {
                base.insert(key.clone(), scalar.clone());
            }
        }
    }

    Ok(())
}

fn is_unset_sentinel(value: &toml::Value) -> bool {
    matches!(value, toml::Value::String(s) if s == UNSET_SENTINEL)
}

fn is_array_patch_table(table: &toml::Table, path: &str) -> ProfileResult<bool> {
    let has_directive =
        table.contains_key(UNSET_SENTINEL) || table.contains_key(APPEND_DIRECTIVE);
    if !has_directive {
        return Ok(false);
    }

    let unknown_key = table
        .keys()
        .find(|k| k.as_str() != UNSET_SENTINEL && k.as_str() != APPEND_DIRECTIVE);
    if let Some(extra) = unknown_key {
        return Err(ProfileError::invalid_unset(
            format!("{path}.{extra}"),
            "array patch table may only contain '$unset' and '$append'",
        ));
    }

    Ok(true)
}

fn apply_array_patch(
    arr: &mut Vec<toml::Value>,
    patch: &toml::Table,
    path: &str,
) -> ProfileResult<()> {
    if let Some(unset_val) = patch.get(UNSET_SENTINEL) {
        match unset_val {
            toml::Value::String(item) => {
                arr.retain(|v| v.as_str() != Some(item.as_str()));
            }
            toml::Value::Array(items) => {
                for item in items {
                    arr.retain(|v| v != item);
                }
            }
            _ => {
                return Err(ProfileError::invalid_unset(
                    path,
                    "array patch '$unset' must be a string or array of values",
                ));
            }
        }
    }

    if let Some(append_val) = patch.get(APPEND_DIRECTIVE) {
        apply_array_append(arr, append_val, path)?;
    }

    Ok(())
}

fn apply_array_append(
    arr: &mut Vec<toml::Value>,
    append_val: &toml::Value,
    path: &str,
) -> ProfileResult<()> {
    match append_val {
        toml::Value::String(item) => {
            let candidate = toml::Value::String(item.clone());
            if !arr.contains(&candidate) {
                arr.push(candidate);
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                if !is_unset_sentinel(item) && !arr.contains(item) {
                    arr.push(item.clone());
                }
            }
        }
        _ => {
            return Err(ProfileError::invalid_unset(
                path,
                "array patch '$append' must be a string or array of values",
            ));
        }
    }
    Ok(())
}

fn apply_unset_directive(
    base: &mut toml::Table,
    directive: &toml::Value,
    prefix: &str,
) -> ProfileResult<()> {
    match directive {
        toml::Value::String(path) => apply_unset_path(base, path, prefix),
        toml::Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let toml::Value::String(path) = item else {
                    let context = if prefix.is_empty() {
                        format!("$unset[{idx}]")
                    } else {
                        format!("{prefix}.$unset[{idx}]")
                    };
                    return Err(ProfileError::invalid_unset(
                        context,
                        "$unset array entries must be strings",
                    ));
                };
                apply_unset_path(base, path, prefix)?;
            }
            Ok(())
        }
        _ => {
            let context = if prefix.is_empty() {
                "$unset".to_owned()
            } else {
                format!("{prefix}.$unset")
            };
            Err(ProfileError::invalid_unset(
                context,
                "$unset must be a string or array of strings",
            ))
        }
    }
}

fn apply_unset_path(base: &mut toml::Table, raw_path: &str, prefix: &str) -> ProfileResult<()> {
    let full_context = if prefix.is_empty() {
        raw_path.to_owned()
    } else {
        format!("{prefix}.{raw_path}")
    };

    if raw_path.is_empty() {
        return Err(ProfileError::invalid_unset(
            full_context,
            "empty $unset path",
        ));
    }

    if let Some(bracket_idx) = raw_path.find('[') {
        if !raw_path.ends_with(']') {
            return Err(ProfileError::invalid_unset(
                full_context,
                "bracket selector must end with ']'",
            ));
        }
        let path_part = &raw_path[..bracket_idx];
        let raw_selector = &raw_path[bracket_idx + 1..raw_path.len() - 1];
        if raw_selector.contains('[') || raw_selector.contains(']') {
            return Err(ProfileError::invalid_unset(
                full_context,
                "nested or malformed brackets in $unset selector",
            ));
        }
        let selector = strip_matching_quotes(raw_selector.trim());
        if path_part.is_empty() || selector.is_empty() {
            return Err(ProfileError::invalid_unset(
                full_context,
                "bracket selector requires non-empty path and element value",
            ));
        }
        return unset_array_element(base, path_part, selector, &full_context);
    }

    if raw_path.contains(']') {
        return Err(ProfileError::invalid_unset(
            full_context,
            "unmatched ']' in $unset path",
        ));
    }

    let segments: Vec<&str> = raw_path.split('.').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return Err(ProfileError::invalid_unset(
            full_context,
            "empty path segment in $unset path",
        ));
    }

    let Some(target_table) = traverse_table_mut(base, &segments[..segments.len() - 1]) else {
        return Ok(());
    };
    let leaf = segments[segments.len() - 1];
    trace!(path = %full_context, "removing key via $unset directive");
    target_table.remove(leaf);
    Ok(())
}

fn unset_array_element(
    base: &mut toml::Table,
    dotted_path: &str,
    selector: &str,
    full_context: &str,
) -> ProfileResult<()> {
    let segments: Vec<&str> = dotted_path.split('.').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return Err(ProfileError::invalid_unset(
            full_context,
            "empty path segment before bracket selector",
        ));
    }

    let Some(target_table) = traverse_table_mut(base, &segments[..segments.len() - 1]) else {
        return Ok(());
    };
    let leaf = segments[segments.len() - 1];
    if let Some(toml::Value::Array(arr)) = target_table.get_mut(leaf) {
        trace!(path = %full_context, selector, "removing matching array elements via $unset");
        arr.retain(|item| !value_matches_selector(item, selector));
    }
    Ok(())
}

fn traverse_table_mut<'a>(
    mut current: &'a mut toml::Table,
    segments: &[&str],
) -> Option<&'a mut toml::Table> {
    for seg in segments {
        current = current.get_mut(*seg)?.as_table_mut()?;
    }
    Some(current)
}

fn prune_empty_tables_along_path(root: &mut toml::Table, dotted_path: &str) {
    let segments: Vec<&str> = dotted_path.split('.').collect();
    if segments.len() <= 1 {
        return;
    }
    prune_empty_tables_recursive(root, &segments[..segments.len() - 1]);
}

fn prune_empty_tables_recursive(table: &mut toml::Table, segments: &[&str]) {
    let Some((&first, rest)) = segments.split_first() else {
        return;
    };
    let should_remove = if let Some(toml::Value::Table(child)) = table.get_mut(first) {
        if !rest.is_empty() {
            prune_empty_tables_recursive(child, rest);
        }
        child.is_empty()
    } else {
        false
    };
    if should_remove {
        table.remove(first);
    }
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn value_matches_selector(item: &toml::Value, selector: &str) -> bool {
    match item {
        toml::Value::String(s) => s == selector,
        toml::Value::Integer(n) => n.to_string() == selector,
        toml::Value::Boolean(b) => b.to_string() == selector,
        _ => false,
    }
}

/// Recursively removes all `$unset` keys and `"$unset"` sentinel string values
/// from tables and arrays before `serde` deserialization.
pub fn strip_unset_sentinels(value: &mut toml::Value) {
    match value {
        toml::Value::Table(map) => {
            map.remove(UNSET_SENTINEL);
            map.retain(|_, v| !is_unset_sentinel(v));
            for (_, v) in map.iter_mut() {
                strip_unset_sentinels(v);
            }
        }
        toml::Value::Array(arr) => {
            arr.retain(|v| !is_unset_sentinel(v));
            for item in arr.iter_mut() {
                strip_unset_sentinels(item);
            }
        }
        _ => {}
    }
}
