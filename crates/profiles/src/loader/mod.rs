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

use crate::error::{ProfileError, ProfileResult};
use crate::schema::TopologyKind;

pub mod defaults;
pub mod merge;

pub use defaults::{
    CORE_DEFAULTS_TOML, FiveLayerSources, LoadedProfile, ProfileLoader,
    load_effective_profile_with_user,
};
pub use merge::{deep_merge_toml, extract_user_aux_config, strip_unset_sentinels};

use merge::{apply_unset_path, prune_empty_tables_along_path};

pub const UNSET_SENTINEL: &str = "$unset";
pub const APPEND_DIRECTIVE: &str = "$append";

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
    pub context_window: Option<u64>,
    pub compaction_trigger_pct: Option<u8>,
    pub compaction_token_threshold: Option<u64>,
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
            && self.context_window.is_none()
            && self.compaction_trigger_pct.is_none()
            && self.compaction_token_threshold.is_none()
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

        if let Some(context_window) = self.context_window {
            let window = i64::try_from(context_window).map_err(|_| {
                ProfileError::invalid_override(
                    format!("context_window={context_window}"),
                    "value exceeds i64::MAX",
                )
            })?;
            insert_dotted_value(
                &mut root,
                "model.context_window",
                toml::Value::Integer(window),
            )?;
        }

        if let Some(compaction_trigger_pct) = self.compaction_trigger_pct {
            insert_dotted_value(
                &mut root,
                "plugins.config.m05_context_hygiene.compaction_trigger_pct",
                toml::Value::Integer(i64::from(compaction_trigger_pct)),
            )?;
        }

        if let Some(compaction_token_threshold) = self.compaction_token_threshold {
            let threshold = i64::try_from(compaction_token_threshold).map_err(|_| {
                ProfileError::invalid_override(
                    format!("compaction_token_threshold={compaction_token_threshold}"),
                    "value exceeds i64::MAX",
                )
            })?;
            insert_dotted_value(
                &mut root,
                "model.compaction_token_threshold",
                toml::Value::Integer(threshold),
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

    pub fn facts_dir(home_dir: &Path) -> PathBuf {
        home_dir.join("facts")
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
