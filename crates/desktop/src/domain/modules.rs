use std::collections::BTreeMap;
use std::path::Path;

use crate::i18n::{Locale, tr};

pub use super::modules_catalog::{
    HOT_PLUG_MODULES, ModuleDurability, ModuleFilter, ModuleKvImpact, ModulePreset, ModuleScope,
    ModuleSpec, find_module_spec, is_cli_minimal_baseline_enabled, is_known_module_id,
    is_minimal_default_enabled,
};

/// Filters out any unknown module IDs when deserializing user/SQLite/TOML overrides.
#[must_use]
pub fn sanitize_module_overrides(raw: &BTreeMap<String, bool>) -> BTreeMap<String, bool> {
    raw.iter()
        .filter(|(k, _)| is_known_module_id(k))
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
    pub effective: bool,
    pub origin: ModuleValueOrigin,
    pub inherited_value: bool,
    pub global_override: Option<bool>,
    pub project_override: Option<bool>,
    pub session_override: Option<bool>,
    pub is_overridden_in_scope: bool,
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
    let g = global.get(spec.id).copied();
    let p = project.and_then(|m| m.get(spec.id).copied());
    let s = session.and_then(|m| m.get(spec.id).copied());

    let (global_eff, global_origin) = match g {
        Some(val) => (val, ModuleValueOrigin::Global),
        None => (spec.default_enabled, ModuleValueOrigin::Default),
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
        ModuleScope::Global => (global_eff, global_origin, spec.default_enabled, g.is_some()),
        ModuleScope::Project => (project_eff, project_origin, global_eff, p.is_some()),
        ModuleScope::Session => (session_eff, session_origin, project_eff, s.is_some()),
    };

    ResolvedModuleState {
        spec,
        effective,
        origin,
        inherited_value,
        global_override: g,
        project_override: p,
        session_override: s,
        is_overridden_in_scope,
    }
}

/// Resolves all 13 hot-pluggable modules at `scope`.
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

/// Builds a `qioqio-profiles` Layer-6 TOML overlay using `[plugins.enabled]` `$append` / `$unset`
/// array-patch directives (plus `disable_scaffolds` when `m12_temporary_scaffolds` is overridden).
///
/// Desktop enables subagent orchestration (`m11_multi_agent_orchestrator`) by default even when no
/// user overrides exist across `Global -> Project -> Session`; users can still disable it in any
/// scope, in which case `$unset` takes precedence.
#[must_use]
pub fn render_desktop_modules_overlay_toml(
    global: &BTreeMap<String, bool>,
    project: Option<&BTreeMap<String, bool>>,
    session: Option<&BTreeMap<String, bool>>,
) -> Option<String> {
    let merged = merge_effective_module_overrides(global, project, session);
    let mut append_ids: Vec<toml::Value> = Vec::new();
    let mut unset_ids: Vec<toml::Value> = Vec::new();
    for spec in HOT_PLUG_MODULES {
        if let Some(&enabled) = merged.get(spec.id) {
            if enabled {
                append_ids.push(toml::Value::String(spec.id.to_owned()));
            } else {
                unset_ids.push(toml::Value::String(spec.id.to_owned()));
            }
        } else if spec.default_enabled && !is_cli_minimal_baseline_enabled(spec.id) {
            append_ids.push(toml::Value::String(spec.id.to_owned()));
        }
    }
    if append_ids.is_empty() && unset_ids.is_empty() {
        return None;
    }

    let mut plugins_tbl = toml::Table::new();
    if let Some(&m12_enabled) = merged.get("m12_temporary_scaffolds") {
        plugins_tbl.insert(
            "disable_scaffolds".to_owned(),
            toml::Value::Boolean(!m12_enabled),
        );
    }
    let mut enabled_patch = toml::Table::new();
    if !unset_ids.is_empty() {
        enabled_patch.insert("$unset".to_owned(), toml::Value::Array(unset_ids));
    }
    if !append_ids.is_empty() {
        enabled_patch.insert("$append".to_owned(), toml::Value::Array(append_ids));
    }
    plugins_tbl.insert("enabled".to_owned(), toml::Value::Table(enabled_patch));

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

/// Safely updates `<project_root>/.qioqio/profile.toml` with the project's module overrides using
/// `[plugins.enabled]` `$append`/`$unset` patches while preserving all other TOML sections intact.
///
/// If `project_root` does not exist on disk (e.g. synthetic/in-memory workspace), returns `Ok(None)`
/// without creating spurious directories.
pub fn sync_project_profile_toml(
    project_root: &Path,
    overrides: &BTreeMap<String, bool>,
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

    if append_ids.is_empty() && unset_ids.is_empty() {
        if let Some(plugins_tbl) = root.get_mut("plugins").and_then(toml::Value::as_table_mut) {
            plugins_tbl.remove("enabled");
            plugins_tbl.remove("disable_scaffolds");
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
            let mut enabled_patch = toml::Table::new();
            if !unset_ids.is_empty() {
                enabled_patch.insert("$unset".to_owned(), toml::Value::Array(unset_ids));
            }
            if !append_ids.is_empty() {
                enabled_patch.insert("$append".to_owned(), toml::Value::Array(append_ids));
            }
            plugins_tbl.insert("enabled".to_owned(), toml::Value::Table(enabled_patch));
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
        assert_eq!(HOT_PLUG_MODULES.len(), 13);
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
        assert!(eff.contains(&"m11_multi_agent_orchestrator".to_owned()));
    }

    #[test]
    fn desktop_default_enables_subagent_orchestrator_and_allows_explicit_opt_out() {
        let empty = BTreeMap::new();
        let resolved = resolve_all_modules(ModuleScope::Global, &empty, None, None);
        let m11 = resolved
            .iter()
            .find(|m| m.spec.id == "m11_multi_agent_orchestrator")
            .copied()
            .expect("m11 in catalog");
        assert!(m11.effective, "Desktop default must enable M11 subagent orchestrator");
        assert_eq!(m11.origin, ModuleValueOrigin::Default);
        assert_eq!(
            resolved.iter().filter(|m| m.effective).count(),
            6,
            "Desktop default baseline has 6 enabled modules (5 CLI minimal + M11)"
        );

        let minimal_src = ProfileSource::inline(
            "minimal.toml",
            r#"
[plugins]
enabled = ["m02_progressive_skills", "m05_context_hygiene", "m06_sandbox_isolation", "m10_safety_guard", "m13_output_compressor"]
"#,
        );

        // Zero user overrides -> overlay still appends M11 over CLI minimal baseline
        let default_overlay_toml = render_desktop_modules_overlay_toml(&empty, None, None)
            .expect("Desktop default must emit M11 overlay");
        assert!(default_overlay_toml.contains("m11_multi_agent_orchestrator"));
        let default_overlay_src =
            ProfileSource::inline("desktop-modules-overlay.toml", default_overlay_toml);
        let loaded_default = ProfileLoader::load_five_layer(&FiveLayerSources {
            scenario: Some(&minimal_src),
            cli_overlays: &[default_overlay_src],
            ..FiveLayerSources::default()
        })
        .expect("load Desktop default overlay over minimal");
        assert!(
            loaded_default
                .profile
                .plugins
                .effective_enabled()
                .iter()
                .any(|id| id == "m11_multi_agent_orchestrator")
        );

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
}
