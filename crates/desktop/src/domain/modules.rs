use std::collections::BTreeMap;
use std::path::Path;

use crate::i18n::{Locale, tr};

pub use super::modules_catalog::{
    HOT_PLUG_MODULES, MODULE_OPTIONS, ModuleDurability, ModuleFilter, ModuleKvImpact,
    ModuleOptionSpec, ModulePreset, ModuleScope, ModuleSpec, find_module_option_spec,
    find_module_spec, is_known_module_id, is_known_module_option_key, is_minimal_default_enabled,
    module_options_for,
};

/// Filters out any unknown module IDs when deserializing user/SQLite/TOML overrides.
#[must_use]
pub fn sanitize_module_overrides(raw: &BTreeMap<String, bool>) -> BTreeMap<String, bool> {
    raw.iter()
        .filter(|(k, _)| is_known_module_id(k))
        .map(|(k, v)| (k.clone(), *v))
        .collect()
}

/// Filters out any unknown module option keys when deserializing user/SQLite/TOML overrides.
#[must_use]
pub fn sanitize_module_option_overrides(raw: &BTreeMap<String, bool>) -> BTreeMap<String, bool> {
    raw.iter()
        .filter(|(k, _)| is_known_module_option_key(k))
        .map(|(k, v)| (k.clone(), *v))
        .collect()
}

/// Where a module's effective enabled value in the active scope came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleValueOrigin {
    Default,
    Global,
    Project,
    Session,
}

impl ModuleValueOrigin {
    #[must_use]
    pub const fn badge_for(self, viewing_scope: ModuleScope, locale: Locale) -> &'static str {
        match (viewing_scope, self) {
            (ModuleScope::Global, Self::Global) => tr(locale, "Custom", "已自定义"),
            (ModuleScope::Project, Self::Project) => tr(locale, "Project", "项目覆写"),
            (ModuleScope::Session, Self::Session) => tr(locale, "Session", "会话覆写"),
            (_, Self::Default) => tr(locale, "Default", "默认"),
            (_, Self::Global) => tr(locale, "From Global", "继承全局"),
            (_, Self::Project) => tr(locale, "From Project", "继承项目"),
            (_, Self::Session) => tr(locale, "Session", "会话覆写"),
        }
    }

    #[must_use]
    pub const fn is_override_at(self, scope: ModuleScope) -> bool {
        matches!(
            (scope, self),
            (ModuleScope::Global, Self::Global)
                | (ModuleScope::Project, Self::Project)
                | (ModuleScope::Session, Self::Session)
        )
    }
}

/// Full resolved state of a single module at a given viewing scope (`Global` / `Project` / `Session`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedModuleState {
    pub spec: &'static ModuleSpec,
    pub baseline_default: bool,
    pub effective: bool,
    pub origin: ModuleValueOrigin,
    pub inherited_value: bool,
    pub global_override: Option<bool>,
    pub project_override: Option<bool>,
    pub session_override: Option<bool>,
    pub is_overridden_in_scope: bool,
}

/// Resolves a single module's effective state and inheritance provenance at `scope`,
/// using `baseline_default` as the active scenario's baseline default before overrides.
#[must_use]
pub fn resolve_module_state_with_default(
    spec: &'static ModuleSpec,
    baseline_default: bool,
    scope: ModuleScope,
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> ResolvedModuleState {
    let g = global.get(spec.id).copied();
    let p = project.and_then(|m| m.get(spec.id).copied());
    let s = session.and_then(|m| m.get(spec.id).copied());

    let (global_eff, global_origin) = match g {
        Some(val) => (val, ModuleValueOrigin::Global),
        None => (baseline_default, ModuleValueOrigin::Default),
    };
    let (project_eff, project_origin) = match p {
        Some(val) => (val, ModuleValueOrigin::Project),
        None => (global_eff, global_origin),
    };
    let (session_eff, session_origin) = match s {
        Some(val) => (val, ModuleValueOrigin::Session),
        None => (project_eff, project_origin),
    };

    let (effective, origin, inherited_value, is_overridden_in_scope) = match scope {
        ModuleScope::Global => (global_eff, global_origin, baseline_default, g.is_some()),
        ModuleScope::Project => (project_eff, project_origin, global_eff, p.is_some()),
        ModuleScope::Session => (session_eff, session_origin, project_eff, s.is_some()),
    };

    ResolvedModuleState {
        spec,
        baseline_default,
        effective,
        origin,
        inherited_value,
        global_override: g,
        project_override: p,
        session_override: s,
        is_overridden_in_scope,
    }
}

/// Resolves a single module's effective state and inheritance provenance at `scope`.
#[must_use]
pub fn resolve_module_state(
    spec: &'static ModuleSpec,
    scope: ModuleScope,
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> ResolvedModuleState {
    resolve_module_state_with_default(spec, spec.default_enabled, scope, global, project, session)
}

/// Resolves all hot-pluggable modules (`M01`–`M17`) at `scope`.
#[must_use]
pub fn resolve_all_modules(
    scope: ModuleScope,
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> Vec<ResolvedModuleState> {
    HOT_PLUG_MODULES
        .iter()
        .map(|spec| resolve_module_state(spec, scope, global, project, session))
        .collect()
}

/// Merges `Global -> Project -> Session` overrides into a single effective override map.
#[must_use]
pub fn merge_effective_module_overrides(
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> BTreeMap<String, bool> {
    let mut merged = sanitize_module_overrides(global);
    if let Some(proj) = project {
        for (k, v) in proj {
            if is_known_module_id(k) {
                merged.insert(k.clone(), *v);
            }
        }
    }
    if let Some(sess) = session {
        for (k, v) in sess {
            if is_known_module_id(k) {
                merged.insert(k.clone(), *v);
            }
        }
    }
    merged
}

/// Counts `(+enabled_overrides, -disabled_overrides)` inside a single scope override map.
#[must_use]
pub fn count_scope_override_deltas(overrides: &BTreeMap<String, bool>) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for (k, &v) in overrides {
        if !is_known_module_id(k) {
            continue;
        }
        if v {
            added += 1;
        } else {
            removed += 1;
        }
    }
    (added, removed)
}

/// Full resolved state of a single configurable module option at a given viewing scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedModuleOptionState {
    pub spec: &'static ModuleOptionSpec,
    pub baseline_default: bool,
    pub effective: bool,
    pub origin: ModuleValueOrigin,
    pub inherited_value: bool,
    pub global_override: Option<bool>,
    pub project_override: Option<bool>,
    pub session_override: Option<bool>,
    pub is_overridden_in_scope: bool,
}

/// Resolves a single module option's effective state and inheritance provenance at `scope`,
/// using `baseline_default` as the active scenario's baseline default before overrides.
#[must_use]
pub fn resolve_module_option_state_with_default(
    spec: &'static ModuleOptionSpec,
    baseline_default: bool,
    scope: ModuleScope,
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> ResolvedModuleOptionState {
    let g = global.get(spec.key).copied();
    let p = project.and_then(|m| m.get(spec.key).copied());
    let s = session.and_then(|m| m.get(spec.key).copied());

    let (global_eff, global_origin) = match g {
        Some(val) => (val, ModuleValueOrigin::Global),
        None => (baseline_default, ModuleValueOrigin::Default),
    };
    let (project_eff, project_origin) = match p {
        Some(val) => (val, ModuleValueOrigin::Project),
        None => (global_eff, global_origin),
    };
    let (session_eff, session_origin) = match s {
        Some(val) => (val, ModuleValueOrigin::Session),
        None => (project_eff, project_origin),
    };

    let (effective, origin, inherited_value, is_overridden_in_scope) = match scope {
        ModuleScope::Global => (global_eff, global_origin, baseline_default, g.is_some()),
        ModuleScope::Project => (project_eff, project_origin, global_eff, p.is_some()),
        ModuleScope::Session => (session_eff, session_origin, project_eff, s.is_some()),
    };

    ResolvedModuleOptionState {
        spec,
        baseline_default,
        effective,
        origin,
        inherited_value,
        global_override: g,
        project_override: p,
        session_override: s,
        is_overridden_in_scope,
    }
}

/// Resolves a single module option's effective state and inheritance provenance at `scope`.
#[must_use]
pub fn resolve_module_option_state(
    spec: &'static ModuleOptionSpec,
    scope: ModuleScope,
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> ResolvedModuleOptionState {
    resolve_module_option_state_with_default(spec, spec.default_value, scope, global, project, session)
}

/// Resolves all configurable options belonging to `module_id` at `scope`.
#[must_use]
pub fn resolve_module_options_for(
    module_id: &str,
    scope: ModuleScope,
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> Vec<ResolvedModuleOptionState> {
    module_options_for(module_id)
        .map(|spec| resolve_module_option_state(spec, scope, global, project, session))
        .collect()
}

/// Merges `Global -> Project -> Session` option overrides into a single effective map.
#[must_use]
pub fn merge_effective_module_option_overrides(
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> BTreeMap<String, bool> {
    let mut merged = sanitize_module_option_overrides(global);
    if let Some(proj) = project {
        for (k, v) in proj {
            if is_known_module_option_key(k) {
                merged.insert(k.clone(), *v);
            }
        }
    }
    if let Some(sess) = session {
        for (k, v) in sess {
            if is_known_module_option_key(k) {
                merged.insert(k.clone(), *v);
            }
        }
    }
    merged
}

/// Counts valid option overrides stored in a single scope map.
#[must_use]
pub fn count_scope_option_overrides(overrides: &BTreeMap<String, bool>) -> usize {
    overrides
        .keys()
        .filter(|k| is_known_module_option_key(k))
        .count()
}

/// Counts valid option overrides belonging to a specific `module_id` in a single scope map.
#[must_use]
pub fn count_module_option_overrides_for_module(
    module_id: &str,
    overrides: &BTreeMap<String, bool>,
) -> usize {
    module_options_for(module_id)
        .filter(|opt| overrides.contains_key(opt.key))
        .count()
}

/// Builds a `qioqio-profiles` Layer-6 TOML overlay using `[plugins.enabled]` `$append` / `$unset`
/// array-patch directives (plus `disable_scaffolds` when `m12_temporary_scaffolds` is overridden).
#[must_use]
pub fn render_desktop_modules_overlay_toml(
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> Option<String> {
    let empty = BTreeMap::new();
    render_desktop_modules_overlay_toml_with_options(global, project, session, &empty, None, None)
}

/// Builds a `qioqio-profiles` Layer-6 TOML overlay combining module enable/disable patches
/// (`[plugins.enabled]`) AND per-module option overrides (`[plugins.config.<module_id>]`).
#[must_use]
pub fn render_desktop_modules_overlay_toml_with_options(
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
    global_options: &BTreeMap<String, bool>,
    project_options: Option<&BTreeMap<String, bool>>,
    session_options: Option<&BTreeMap<String, bool>>,
) -> Option<String> {
    let merged = merge_effective_module_overrides(global, project, session);
    let merged_options =
        merge_effective_module_option_overrides(global_options, project_options, session_options);

    let mut append_ids: Vec<toml::Value> = Vec::new();
    let mut unset_ids: Vec<toml::Value> = Vec::new();
    for spec in HOT_PLUG_MODULES {
        if let Some(&enabled) = merged.get(spec.id) {
            if enabled {
                append_ids.push(toml::Value::String(spec.id.to_owned()));
            } else {
                unset_ids.push(toml::Value::String(spec.id.to_owned()));
            }
        }
    }
    if append_ids.is_empty() && unset_ids.is_empty() && merged_options.is_empty() {
        return None;
    }

    let mut plugins_tbl = toml::Table::new();
    if let Some(&m12_enabled) = merged.get("m12_temporary_scaffolds") {
        plugins_tbl.insert(
            "disable_scaffolds".to_owned(),
            toml::Value::Boolean(!m12_enabled),
        );
    }
    if !append_ids.is_empty() || !unset_ids.is_empty() {
        let mut enabled_patch = toml::Table::new();
        if !unset_ids.is_empty() {
            enabled_patch.insert("$unset".to_owned(), toml::Value::Array(unset_ids));
        }
        if !append_ids.is_empty() {
            enabled_patch.insert("$append".to_owned(), toml::Value::Array(append_ids));
        }
        plugins_tbl.insert("enabled".to_owned(), toml::Value::Table(enabled_patch));
    }

    if !merged_options.is_empty() {
        let mut config_tbl = toml::Table::new();
        for opt in MODULE_OPTIONS {
            if let Some(&val) = merged_options.get(opt.key) {
                let mod_entry = config_tbl
                    .entry(opt.module_id.to_owned())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if let Some(mod_tbl) = mod_entry.as_table_mut() {
                    mod_tbl.insert(opt.toml_key.to_owned(), toml::Value::Boolean(val));
                }
            }
        }
        if !config_tbl.is_empty() {
            plugins_tbl.insert("config".to_owned(), toml::Value::Table(config_tbl));
        }
    }

    let mut root = toml::Table::new();
    root.insert("plugins".to_owned(), toml::Value::Table(plugins_tbl));

    let body = toml::to_string_pretty(&root).ok()?;
    Some(format!(
        "# Auto-generated by qioqio-desktop (Global -> Project -> Session effective module overlay)\n{body}"
    ))
}

/// Reads an optional default scenario id from `<project_root>/.qioqio/profile.toml`
/// (`[scenario].id` or `[ux].default_scenario`) if present.
#[must_use]
pub fn read_project_profile_default_scenario(project_root: &Path) -> Option<String> {
    let profile_path = project_root.join(".qioqio").join("profile.toml");
    let raw = std::fs::read_to_string(&profile_path).ok()?;
    let table = toml::from_str::<toml::Table>(&raw).ok()?;
    let scenario_id = table
        .get("scenario")
        .and_then(toml::Value::as_table)
        .and_then(|s| s.get("id"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            table
                .get("ux")
                .and_then(toml::Value::as_table)
                .and_then(|u| u.get("default_scenario"))
                .and_then(toml::Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(crate::domain::normalize_desktop_scenario_id(scenario_id))
}

/// Reads project-level module overrides from `<project_root>/.qioqio/profile.toml` if present.
/// Supports both array-patch syntax (`[plugins.enabled]` with `$append` / `$unset`) and legacy
/// explicit `plugins.enabled = [...]` arrays (interpreted relative to the minimal baseline).
#[must_use]
pub fn read_project_profile_module_overrides(project_root: &Path) -> BTreeMap<String, bool> {
    let profile_path = project_root.join(".qioqio").join("profile.toml");
    let Ok(raw) = std::fs::read_to_string(&profile_path) else {
        return BTreeMap::new();
    };
    let Ok(table) = toml::from_str::<toml::Table>(&raw) else {
        return BTreeMap::new();
    };
    let Some(plugins_tbl) = table.get("plugins").and_then(toml::Value::as_table) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    match plugins_tbl.get("enabled") {
        Some(toml::Value::Table(patch)) => {
            if let Some(unset) = patch.get("$unset") {
                for id in extract_string_list(unset) {
                    if is_known_module_id(&id) {
                        out.insert(id, false);
                    }
                }
            }
            if let Some(append) = patch.get("$append") {
                for id in extract_string_list(append) {
                    if is_known_module_id(&id) {
                        out.insert(id, true);
                    }
                }
            }
        }
        Some(toml::Value::Array(items)) => {
            let enabled_set: std::collections::BTreeSet<&str> = items
                .iter()
                .filter_map(toml::Value::as_str)
                .filter(|s| is_known_module_id(s))
                .collect();
            for spec in HOT_PLUG_MODULES {
                let on = enabled_set.contains(spec.id);
                if on != spec.default_enabled {
                    out.insert(spec.id.to_owned(), on);
                }
            }
        }
        _ => {}
    }
    if plugins_tbl
        .get("disable_scaffolds")
        .and_then(toml::Value::as_bool)
        == Some(true)
    {
        out.insert("m12_temporary_scaffolds".to_owned(), false);
    }
    out
}

fn extract_string_list(val: &toml::Value) -> Vec<String> {
    match val {
        toml::Value::String(s) => vec![s.clone()],
        toml::Value::Array(arr) => arr
            .iter()
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads project-level per-module option overrides (`[plugins.config.<module_id>].<toml_key>`)
/// from `<project_root>/.qioqio/profile.toml` if present.
#[must_use]
pub fn read_project_profile_module_option_overrides(project_root: &Path) -> BTreeMap<String, bool> {
    let profile_path = project_root.join(".qioqio").join("profile.toml");
    let Ok(raw) = std::fs::read_to_string(&profile_path) else {
        return BTreeMap::new();
    };
    let Ok(table) = toml::from_str::<toml::Table>(&raw) else {
        return BTreeMap::new();
    };
    let Some(config_tbl) = table
        .get("plugins")
        .and_then(toml::Value::as_table)
        .and_then(|p| p.get("config"))
        .and_then(toml::Value::as_table)
    else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for opt in MODULE_OPTIONS {
        if let Some(val) = config_tbl
            .get(opt.module_id)
            .and_then(toml::Value::as_table)
            .and_then(|m| m.get(opt.toml_key))
            .and_then(toml::Value::as_bool)
        {
            out.insert(opt.key.to_owned(), val);
        }
    }
    out
}

/// Safely updates `<project_root>/.qioqio/profile.toml` with the project's module overrides using
/// `[plugins.enabled]` `$append`/`$unset` patches while preserving all other TOML sections intact.
pub fn sync_project_profile_toml(
    project_root: &Path,
    overrides: &BTreeMap<String, bool>,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    sync_project_profile_toml_with_options(project_root, overrides, &BTreeMap::new())
}

/// Safely updates `<project_root>/.qioqio/profile.toml` with BOTH module enable/disable overrides
/// AND per-module option overrides (`[plugins.config.<module_id>]`), preserving all unrelated keys.
pub fn sync_project_profile_toml_with_options(
    project_root: &Path,
    overrides: &BTreeMap<String, bool>,
    option_overrides: &BTreeMap<String, bool>,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    if !project_root.is_dir() {
        return Ok(None);
    }
    let qio_dir = project_root.join(".qioqio");
    let profile_path = qio_dir.join("profile.toml");
    let existed = profile_path.is_file();

    let mut root: toml::Table = if existed {
        let raw = std::fs::read_to_string(&profile_path)?;
        toml::from_str::<toml::Table>(&raw).unwrap_or_default()
    } else {
        toml::Table::new()
    };

    let clean = sanitize_module_overrides(overrides);
    let clean_opts = sanitize_module_option_overrides(option_overrides);
    let mut append_ids: Vec<toml::Value> = Vec::new();
    let mut unset_ids: Vec<toml::Value> = Vec::new();
    for spec in HOT_PLUG_MODULES {
        if let Some(&on) = clean.get(spec.id) {
            if on {
                append_ids.push(toml::Value::String(spec.id.to_owned()));
            } else {
                unset_ids.push(toml::Value::String(spec.id.to_owned()));
            }
        }
    }

    if append_ids.is_empty() && unset_ids.is_empty() && clean_opts.is_empty() {
        if let Some(plugins_tbl) = root.get_mut("plugins").and_then(toml::Value::as_table_mut) {
            plugins_tbl.remove("enabled");
            plugins_tbl.remove("disable_scaffolds");
            if let Some(cfg_tbl) = plugins_tbl.get_mut("config").and_then(toml::Value::as_table_mut)
            {
                for opt in MODULE_OPTIONS {
                    if let Some(mod_tbl) =
                        cfg_tbl.get_mut(opt.module_id).and_then(toml::Value::as_table_mut)
                    {
                        mod_tbl.remove(opt.toml_key);
                    }
                }
                cfg_tbl.retain(|_, v| v.as_table().is_none_or(|t| !t.is_empty()));
                if cfg_tbl.is_empty() {
                    plugins_tbl.remove("config");
                }
            }
            if plugins_tbl.is_empty() {
                root.remove("plugins");
            }
        }
        if !existed {
            return Ok(None);
        }
    } else {
        let plugins_entry = root
            .entry("plugins".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !plugins_entry.is_table() {
            *plugins_entry = toml::Value::Table(toml::Table::new());
        }
        if let Some(plugins_tbl) = plugins_entry.as_table_mut() {
            match clean.get("m12_temporary_scaffolds").copied() {
                Some(m12_on) => {
                    plugins_tbl.insert(
                        "disable_scaffolds".to_owned(),
                        toml::Value::Boolean(!m12_on),
                    );
                }
                None => {
                    plugins_tbl.remove("disable_scaffolds");
                }
            }
            if append_ids.is_empty() && unset_ids.is_empty() {
                plugins_tbl.remove("enabled");
            } else {
                let mut enabled_patch = toml::Table::new();
                if !unset_ids.is_empty() {
                    enabled_patch.insert("$unset".to_owned(), toml::Value::Array(unset_ids));
                }
                if !append_ids.is_empty() {
                    enabled_patch.insert("$append".to_owned(), toml::Value::Array(append_ids));
                }
                plugins_tbl.insert("enabled".to_owned(), toml::Value::Table(enabled_patch));
            }

            if clean_opts.is_empty() {
                if let Some(cfg_tbl) =
                    plugins_tbl.get_mut("config").and_then(toml::Value::as_table_mut)
                {
                    for opt in MODULE_OPTIONS {
                        if let Some(mod_tbl) =
                            cfg_tbl.get_mut(opt.module_id).and_then(toml::Value::as_table_mut)
                        {
                            mod_tbl.remove(opt.toml_key);
                        }
                    }
                    cfg_tbl.retain(|_, v| v.as_table().is_none_or(|t| !t.is_empty()));
                    if cfg_tbl.is_empty() {
                        plugins_tbl.remove("config");
                    }
                }
            } else {
                let cfg_entry = plugins_tbl
                    .entry("config".to_owned())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if !cfg_entry.is_table() {
                    *cfg_entry = toml::Value::Table(toml::Table::new());
                }
                if let Some(cfg_tbl) = cfg_entry.as_table_mut() {
                    for opt in MODULE_OPTIONS {
                        if let Some(&val) = clean_opts.get(opt.key) {
                            let mod_entry = cfg_tbl
                                .entry(opt.module_id.to_owned())
                                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                            if !mod_entry.is_table() {
                                *mod_entry = toml::Value::Table(toml::Table::new());
                            }
                            if let Some(mod_tbl) = mod_entry.as_table_mut() {
                                mod_tbl.insert(opt.toml_key.to_owned(), toml::Value::Boolean(val));
                            }
                        } else if let Some(mod_tbl) =
                            cfg_tbl.get_mut(opt.module_id).and_then(toml::Value::as_table_mut)
                        {
                            mod_tbl.remove(opt.toml_key);
                        }
                    }
                    cfg_tbl.retain(|_, v| v.as_table().is_none_or(|t| !t.is_empty()));
                    if cfg_tbl.is_empty() {
                        plugins_tbl.remove("config");
                    }
                }
            }
        }
    }

    std::fs::create_dir_all(&qio_dir)?;
    let encoded = toml::to_string_pretty(&root)?;
    let tmp_path = qio_dir.join(".profile.toml.tmp");
    std::fs::write(&tmp_path, encoded)?;
    std::fs::rename(&tmp_path, &profile_path)?;
    Ok(Some(profile_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_profiles::{FiveLayerSources, ProfileLoader, ProfileSource};

    #[test]
    fn catalog_matches_known_plugin_ids_one_to_one() {
        let catalog_ids: Vec<&str> = HOT_PLUG_MODULES.iter().map(|m| m.id).collect();
        assert_eq!(catalog_ids, qioqio_profiles::KNOWN_PLUGIN_IDS);
        assert_eq!(HOT_PLUG_MODULES.len(), 17);
    }

    #[test]
    fn module_preset_titles_match_actual_enabled_counts() {
        for preset in ModulePreset::ALL {
            let count = HOT_PLUG_MODULES
                .iter()
                .filter(|m| preset.enables(m.id))
                .count();
            let token = format!("({count})");
            assert!(
                preset.title_for(Locale::EnUs).contains(&token),
                "EN title '{}' does not match enabled count {count}",
                preset.title_for(Locale::EnUs)
            );
            assert!(
                preset.title_for(Locale::ZhCn).contains(&token),
                "ZH title '{}' does not match enabled count {count}",
                preset.title_for(Locale::ZhCn)
            );
        }
    }

    #[test]
    fn three_layer_inheritance_and_overlay_load_via_profile_loader() {
        let mut global = BTreeMap::new();
        global.insert("m01_exact_search".to_owned(), true);
        global.insert("m07_deterministic_verifier".to_owned(), true);

        let mut project = BTreeMap::new();
        project.insert("m07_deterministic_verifier".to_owned(), false);
        project.insert("m13_output_compressor".to_owned(), false);

        let mut session = BTreeMap::new();
        session.insert("m08_clean_critic".to_owned(), true);
        session.insert("m13_output_compressor".to_owned(), true);

        let m01 = resolve_module_state(
            find_module_spec("m01_exact_search").unwrap(),
            ModuleScope::Session,
            &global,
            Some(&project),
            Some(&session),
        );
        assert!(m01.effective);
        assert_eq!(m01.origin, ModuleValueOrigin::Global);
        assert!(!m01.is_overridden_in_scope);

        let m07 = resolve_module_state(
            find_module_spec("m07_deterministic_verifier").unwrap(),
            ModuleScope::Session,
            &global,
            Some(&project),
            Some(&session),
        );
        assert!(!m07.effective);
        assert_eq!(m07.origin, ModuleValueOrigin::Project);

        let m13 = resolve_module_state(
            find_module_spec("m13_output_compressor").unwrap(),
            ModuleScope::Session,
            &global,
            Some(&project),
            Some(&session),
        );
        assert!(m13.effective);
        assert_eq!(m13.origin, ModuleValueOrigin::Session);
        assert!(m13.is_overridden_in_scope);

        let overlay_toml =
            render_desktop_modules_overlay_toml(&global, Some(&project), Some(&session))
                .expect("non-empty overlay");
        let overlay_src = ProfileSource::inline("desktop-modules-overlay.toml", overlay_toml);
        let minimal_src = ProfileSource::inline(
            "minimal.toml",
            r#"
[plugins]
enabled = ["m02_progressive_skills", "m05_context_hygiene", "m06_sandbox_isolation", "m10_safety_guard", "m13_output_compressor"]
"#,
        );
        let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
            scenario: Some(&minimal_src),
            cli_overlays: &[overlay_src],
            ..FiveLayerSources::default()
        })
        .expect("load overlay over minimal");

        let eff = loaded.profile.plugins.effective_enabled();
        assert!(eff.contains(&"m01_exact_search".to_owned()));
        assert!(!eff.contains(&"m07_deterministic_verifier".to_owned()));
        assert!(eff.contains(&"m08_clean_critic".to_owned()));
        assert!(eff.contains(&"m13_output_compressor".to_owned()));
        assert!(eff.contains(&"m10_safety_guard".to_owned()));
        assert!(!eff.contains(&"m11_multi_agent_orchestrator".to_owned()));
    }

    #[test]
    fn desktop_uses_cli_minimal_default_and_allows_explicit_opt_out() {
        let empty = BTreeMap::new();
        let resolved = resolve_all_modules(ModuleScope::Global, &empty, None, None);
        let m11 = resolved
            .iter()
            .find(|m| m.spec.id == "m11_multi_agent_orchestrator")
            .copied()
            .expect("m11 in catalog");
        assert!(!m11.effective);
        assert_eq!(m11.origin, ModuleValueOrigin::Default);
        assert_eq!(resolved.iter().filter(|m| m.effective).count(), 5);
        assert!(render_desktop_modules_overlay_toml(&empty, None, None).is_none());

        // Explicit user opt-out disables M11 via $unset even over software-dev
        let mut opt_out = BTreeMap::new();
        opt_out.insert("m11_multi_agent_orchestrator".to_owned(), false);
        let opt_out_toml = render_desktop_modules_overlay_toml(&opt_out, None, None)
            .expect("opt-out emits $unset overlay");
        let software_dev_src = ProfileSource::inline(
            "software-dev.toml",
            r#"
[plugins]
enabled = ["m02_progressive_skills", "m05_context_hygiene", "m06_sandbox_isolation", "m10_safety_guard", "m11_multi_agent_orchestrator", "m13_output_compressor"]
"#,
        );
        let opt_out_src = ProfileSource::inline("desktop-modules-overlay.toml", opt_out_toml);
        let loaded_opt_out = ProfileLoader::load_five_layer(&FiveLayerSources {
            scenario: Some(&software_dev_src),
            cli_overlays: &[opt_out_src],
            ..FiveLayerSources::default()
        })
        .expect("load M11 opt-out overlay");
        assert!(
            !loaded_opt_out
                .profile
                .plugins
                .effective_enabled()
                .iter()
                .any(|id| id == "m11_multi_agent_orchestrator")
        );
    }

    #[test]
    fn sync_project_profile_toml_preserves_existing_sections_and_roundtrips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let qio = dir.path().join(".qioqio");
        std::fs::create_dir_all(&qio).unwrap();
        std::fs::write(
            qio.join("profile.toml"),
            "[ux]\ndefault_scenario = \"software-dev\"\n\n[model]\ndefault_model = \"claude-sonnet-4-5\"\n",
        )
        .unwrap();

        let mut ov = BTreeMap::new();
        ov.insert("m01_exact_search".to_owned(), true);
        ov.insert("m12_temporary_scaffolds".to_owned(), false);

        let written = sync_project_profile_toml(dir.path(), &ov)
            .expect("sync")
            .expect("path");
        assert!(written.is_file());

        let raw = std::fs::read_to_string(&written).unwrap();
        assert!(raw.contains("default_scenario = \"software-dev\""));
        assert!(raw.contains("default_model = \"claude-sonnet-4-5\""));
        assert!(raw.contains("disable_scaffolds = true"));

        let parsed = read_project_profile_module_overrides(dir.path());
        assert_eq!(parsed, ov);

        // Clearing overrides removes [plugins] while preserving [ux] and [model]
        sync_project_profile_toml(dir.path(), &BTreeMap::new()).expect("clear");
        let after = std::fs::read_to_string(&written).unwrap();
        assert!(after.contains("default_scenario = \"software-dev\""));
        assert!(!after.contains("[plugins"));
        assert!(read_project_profile_module_overrides(dir.path()).is_empty());
    }

    #[test]
    fn module_options_inheritance_overlay_profile_loader_and_project_sync() {
        let m11_opts: Vec<_> = module_options_for("m11_multi_agent_orchestrator").collect();
        let sub_to_lead = m11_opts
            .iter()
            .find(|o| o.toml_key == "subagent_to_leader_messaging")
            .expect("M11 subagent_to_leader_messaging option");
        let lead_to_sub = m11_opts
            .iter()
            .find(|o| o.toml_key == "leader_to_subagent_steering")
            .expect("M11 leader_to_subagent_steering option");
        assert!(sub_to_lead.default_value);
        assert!(lead_to_sub.default_value);

        // Layered Global -> Project -> Session resolution
        let mut global_opts = BTreeMap::new();
        global_opts.insert(sub_to_lead.key.to_owned(), false);
        global_opts.insert(lead_to_sub.key.to_owned(), false);

        let mut proj_opts = BTreeMap::new();
        proj_opts.insert(lead_to_sub.key.to_owned(), true);

        let mut sess_opts = BTreeMap::new();
        sess_opts.insert(sub_to_lead.key.to_owned(), true);

        let r_sub = resolve_module_option_state(
            sub_to_lead,
            ModuleScope::Session,
            &global_opts,
            Some(&proj_opts),
            Some(&sess_opts),
        );
        assert!(r_sub.effective);
        assert_eq!(r_sub.origin, ModuleValueOrigin::Session);
        assert!(r_sub.is_overridden_in_scope);

        let r_lead = resolve_module_option_state(
            lead_to_sub,
            ModuleScope::Session,
            &global_opts,
            Some(&proj_opts),
            Some(&sess_opts),
        );
        assert!(r_lead.effective);
        assert_eq!(r_lead.origin, ModuleValueOrigin::Project);
        assert!(!r_lead.is_overridden_in_scope);

        // Overlay TOML loads cleanly via ProfileLoader into M11MultiAgentOrchestratorConfig
        let mut g_only = BTreeMap::new();
        g_only.insert(lead_to_sub.key.to_owned(), false);
        let overlay_toml = render_desktop_modules_overlay_toml_with_options(
            &BTreeMap::new(),
            None,
            None,
            &g_only,
            None,
            None,
        )
        .expect("option-only overlay emits TOML");
        assert!(overlay_toml.contains("[plugins.config.m11_multi_agent_orchestrator]"));
        assert!(overlay_toml.contains("leader_to_subagent_steering = false"));

        let overlay_src = ProfileSource::inline("desktop-modules-overlay.toml", overlay_toml);
        let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
            cli_overlays: &[overlay_src],
            ..FiveLayerSources::default()
        })
        .expect("ProfileLoader loads M11 option overlay");
        assert!(loaded.profile.plugins.config.m11_multi_agent_orchestrator.subagent_to_leader_messaging);
        assert!(!loaded.profile.plugins.config.m11_multi_agent_orchestrator.leader_to_subagent_steering);

        // Project .qioqio/profile.toml roundtrips option overrides cleanly
        let dir = tempfile::tempdir().expect("tempdir");
        let written = sync_project_profile_toml_with_options(dir.path(), &BTreeMap::new(), &g_only)
            .expect("sync options")
            .expect("written path");
        assert!(written.is_file());
        let parsed_opts = read_project_profile_module_option_overrides(dir.path());
        assert_eq!(parsed_opts, g_only);

        sync_project_profile_toml_with_options(dir.path(), &BTreeMap::new(), &BTreeMap::new())
            .expect("clear options");
        assert!(read_project_profile_module_option_overrides(dir.path()).is_empty());
    }
}
