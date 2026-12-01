use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use qioqio_core::ReasoningEffort;
use qioqio_profiles::{KNOWN_PLUGIN_IDS, ProfileConfig, QioqioHome, UserAuxConfig, extract_user_aux_config};

use crate::auth::store::{set_toml_subtable_value, update_toml_file, update_user_config};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::settings::{
    bb_str, current_setting_value, effort_label, network_str, sandbox_str, topology_str,
};
use crate::interactive::settings_catalog::{
    PendingSettingsDiff, SETTINGS_CATALOG, SettingScope, SettingsChange, SettingsSection,
};

fn write_change_to_toml(
    tbl: &mut toml::Table,
    ch: &SettingsChange,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    locale: Locale,
) {
    match ch.key.as_str() {
        "language" => {
            set_toml_subtable_value(tbl, "ui", "language", toml::Value::String(locale.code().to_owned()));
        }
        "default_ui" => set_toml_subtable_value(
            tbl,
            "ui",
            "default_ui",
            toml::Value::String(user_aux.default_ui.clone().unwrap_or_else(|| "auto".to_owned())),
        ),
        "bell_on_idle" => set_toml_subtable_value(
            tbl,
            "ux",
            "bell_on_idle",
            toml::Value::Boolean(user_aux.bell_on_idle.unwrap_or(true)),
        ),
        "self_heal" => set_toml_subtable_value(
            tbl,
            "ux",
            "self_heal",
            toml::Value::Boolean(user_aux.self_heal.unwrap_or(true)),
        ),
        "self_heal_interval_secs" => set_toml_subtable_value(
            tbl,
            "ux",
            "self_heal_interval_secs",
            toml::Value::Integer(i64::try_from(
                user_aux
                    .self_heal_interval_secs
                    .unwrap_or(crate::interactive::settings::DEFAULT_SELF_HEAL_INTERVAL_SECS),
            )
            .unwrap_or(300)),
        ),
        "hud_enabled" => set_toml_subtable_value(
            tbl,
            "ux",
            "hud_enabled",
            toml::Value::Boolean(user_aux.hud_enabled.unwrap_or(true)),
        ),
        "reasoning_effort" => set_toml_subtable_value(
            tbl,
            "model",
            "reasoning_effort",
            toml::Value::String(
                effort_label(profile.model.reasoning_effort.unwrap_or(ReasoningEffort::Medium))
                    .to_owned(),
            ),
        ),
        "model.max_tokens" => {
            // `auto` persists as the loader's `$unset` sentinel so no layer keeps a pinned cap.
            let value = match profile.model.max_tokens.filter(|n| *n > 0) {
                Some(n) => toml::Value::Integer(i64::from(n)),
                None => toml::Value::String("$unset".to_owned()),
            };
            set_toml_subtable_value(tbl, "model", "max_tokens", value);
        }
        "max_steps" | "max_tokens" | "max_wall_secs" => {
            if let Ok(sb) = toml::Value::try_from(profile.safety.budget) {
                let entry = tbl
                    .entry("safety")
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if let Some(st) = entry.as_table_mut() {
                    st.insert("budget".to_owned(), sb);
                }
            }
        }
        id if KNOWN_PLUGIN_IDS.contains(&id) => {
            let vals = profile
                .plugins
                .enabled
                .iter()
                .map(|s| toml::Value::String(s.clone()))
                .collect();
            set_toml_subtable_value(tbl, "plugins", "enabled", toml::Value::Array(vals));
            if id == "m12_temporary_scaffolds" {
                set_toml_subtable_value(
                    tbl,
                    "plugins",
                    "disable_scaffolds",
                    toml::Value::Boolean(profile.plugins.disable_scaffolds),
                );
            }
        }
        "hitl_enabled" | "blackboard_backend" => {
            if let Ok(cfg_val) = toml::Value::try_from(&profile.plugins.config) {
                set_toml_subtable_value(tbl, "plugins", "config", cfg_val);
            }
        }
        k if k.starts_with("m0") || k.starts_with("m1") => {
            if let Ok(cfg_val) = toml::Value::try_from(&profile.plugins.config) {
                set_toml_subtable_value(tbl, "plugins", "config", cfg_val);
            }
            if k == "m11.default_topology" {
                set_toml_subtable_value(
                    tbl,
                    "scenario",
                    "topology",
                    toml::Value::String(topology_str(profile.scenario.topology).to_owned()),
                );
            }
        }
        "sandbox_backend" => {
            set_toml_subtable_value(
                tbl,
                "sandbox",
                "kind",
                toml::Value::String(sandbox_str(profile.sandbox.kind).to_owned()),
            );
        }
        "sandbox_mode" => {
            set_toml_subtable_value(
                tbl,
                "sandbox",
                "mode",
                toml::Value::String(profile.sandbox.mode.clone()),
            );
        }
        "network_mode" => {
            set_toml_subtable_value(
                tbl,
                "safety",
                "network_mode",
                toml::Value::String(network_str(profile.safety.network_mode).to_owned()),
            );
            set_toml_subtable_value(
                tbl,
                "sandbox",
                "network_allowed",
                toml::Value::Boolean(profile.sandbox.network_allowed),
            );
            let doms = profile
                .safety
                .allowed_domains
                .iter()
                .map(|d| toml::Value::String(d.clone()))
                .collect();
            set_toml_subtable_value(tbl, "safety", "allowed_domains", toml::Value::Array(doms));
        }
        "worker_executor" | "planner_executor" | "reviewer_executor" => {
            if let Ok(roles_val) = toml::Value::try_from(&profile.roles) {
                tbl.insert("roles".to_owned(), roles_val);
            }
        }
        _ => {}
    }
}

pub fn persist_changes_to_scope(
    changes: &[SettingsChange],
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    locale: Locale,
    qioqio_home: &Path,
    workdir: &Path,
    persist_user_config: bool,
) -> Result<()> {
    let user_changes: Vec<&SettingsChange> = changes
        .iter()
        .filter(|c| c.scope == SettingScope::User)
        .collect();
    if !user_changes.is_empty() && persist_user_config {
        update_user_config(qioqio_home, |tbl| {
            for ch in user_changes {
                write_change_to_toml(tbl, ch, profile, user_aux, locale);
            }
        })?;
    }

    let proj_changes: Vec<&SettingsChange> = changes
        .iter()
        .filter(|c| c.scope == SettingScope::Project)
        .collect();
    if !proj_changes.is_empty() {
        let proj_path = workdir.join(".qioqio").join("profile.toml");
        update_toml_file(&proj_path, |tbl| {
            for ch in proj_changes {
                write_change_to_toml(tbl, ch, profile, user_aux, locale);
            }
        })?;
    }
    Ok(())
}

pub fn push_recent_model(recent: &mut Vec<String>, model: &str) {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return;
    }
    recent.retain(|m| m != trimmed);
    recent.insert(0, trimmed.to_owned());
    recent.truncate(12);
}

pub fn load_user_aux_from_home(qioqio_home: &Path) -> UserAuxConfig {
    let path = QioqioHome::config_path(qioqio_home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return UserAuxConfig::default();
    };
    let Ok(mut table) = toml::from_str::<toml::Table>(&raw) else {
        return UserAuxConfig::default();
    };
    extract_user_aux_config(&mut table)
}

pub fn load_default_model_and_effort_from_home(
    qioqio_home: &Path,
) -> (Option<String>, Option<ReasoningEffort>) {
    let path = QioqioHome::config_path(qioqio_home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (None, None);
    };
    let Ok(table) = toml::from_str::<toml::Table>(&raw) else {
        return (None, None);
    };
    let model_tbl = table.get("model").and_then(|v| v.as_table());
    let default_model = model_tbl
        .and_then(|m| m.get("default_model"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let effort = model_tbl
        .and_then(|m| m.get("reasoning_effort"))
        .and_then(|v| v.as_str())
        .and_then(crate::interactive::settings::parse_effort);
    (default_model, effort)
}

pub fn persist_global_model_defaults(
    qioqio_home: &Path,
    model: &str,
    effort: ReasoningEffort,
    recent_models: &[String],
) -> Result<()> {
    update_user_config(qioqio_home, |tbl| {
        set_toml_subtable_value(
            tbl,
            "model",
            "default_model",
            toml::Value::String(model.to_owned()),
        );
        set_toml_subtable_value(
            tbl,
            "model",
            "reasoning_effort",
            toml::Value::String(effort_label(effort).to_owned()),
        );
        if let Some(roles_tbl) = tbl.get_mut("roles").and_then(|v| v.as_table_mut())
            && let Some(worker_tbl) = roles_tbl.get_mut("worker").and_then(|v| v.as_table_mut())
        {
            worker_tbl.insert("model".to_owned(), toml::Value::String(model.to_owned()));
        }
        let rec_arr = recent_models
            .iter()
            .map(|m| toml::Value::String(m.clone()))
            .collect();
        set_toml_subtable_value(tbl, "ux", "recent_models", toml::Value::Array(rec_arr));
    })?;
    Ok(())
}

pub fn format_settings_text(
    locale: Locale,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Settings [Scope: {}]:", scope.label(locale));
    for section in [
        SettingsSection::General,
        SettingsSection::Plugins,
        SettingsSection::InfraAndRoles,
    ] {
        let _ = writeln!(out, "\n{}", section.title(locale));
        for meta in SETTINGS_CATALOG.iter().filter(|m| m.section == section) {
            let val = current_setting_value(meta.id, profile, user_aux, locale);
            let dur = meta.durability.map(|d| format!(" {}", d.label())).unwrap_or_default();
            let _ = writeln!(
                out,
                "  - {:<30} = {:<18} [{}]{dur} — {} ({})",
                meta.id,
                val,
                meta.kv_impact.badge(locale),
                meta.title(locale),
                meta.desc(locale)
            );
        }
    }
    out.trim_end().to_owned()
}

pub fn format_plugins_text(locale: Locale, profile: &ProfileConfig, scope: SettingScope) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} [Scope: {}]:",
        tr(locale, TextKey::SettingsSecPlugins),
        scope.label(locale)
    );
    for meta in SETTINGS_CATALOG
        .iter()
        .filter(|m| m.section == SettingsSection::Plugins)
    {
        let val = current_setting_value(meta.id, profile, &UserAuxConfig::default(), locale);
        let state_badge = if val == "true" {
            "ON"
        } else if val == "false" {
            "OFF"
        } else {
            val.as_str()
        };
        let dur = meta
            .durability
            .map(crate::interactive::settings_catalog::DurabilityBadge::label)
            .unwrap_or("[Substrate]");
        let _ = writeln!(
            out,
            "  - {:<30} [{:<5}] {dur} [{}] — {} ({})",
            meta.id,
            state_badge,
            meta.kv_impact.badge(locale),
            meta.title(locale),
            meta.desc(locale)
        );
    }
    out.trim_end().to_owned()
}

pub fn format_nl_diff_text(diff: &PendingSettingsDiff, locale: Locale) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}:", tr(locale, TextKey::NlDiffTitle));
    for ch in &diff.changes {
        let title = match locale {
            Locale::EnUs => &ch.title_en,
            Locale::ZhCn => &ch.title_zh,
        };
        let _ = writeln!(
            out,
            "  * {} ({}): {} -> {} [{}] [{}]",
            ch.key,
            title,
            ch.old_value,
            ch.new_value,
            ch.kv_impact.badge(locale),
            ch.scope.label(locale)
        );
        if let Some(w) = &ch.warning {
            let _ = writeln!(out, "    ! {w}");
        }
    }
    out.trim_end().to_owned()
}

pub(crate) fn _bb_name_unused_guard() -> &'static str {
    bb_str(qioqio_profiles::BlackboardBackend::JsonlGit)
}
