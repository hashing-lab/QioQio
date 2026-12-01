use tracing::trace;

use crate::error::{ProfileError, ProfileResult};
use crate::schema::UserAuxConfig;

use super::{APPEND_DIRECTIVE, UNSET_SENTINEL};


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
    let self_heal = lookup_bool(ux.as_ref(), "self_heal")
        .or_else(|| lookup_bool(ui.as_ref(), "self_heal"));
    let self_heal_interval_secs = lookup_u64(ux.as_ref(), "self_heal_interval_secs")
        .or_else(|| lookup_u64(ui.as_ref(), "self_heal_interval_secs"));
    let recent_models = lookup_string_vec(ux.as_ref(), "recent_models")
        .or_else(|| lookup_string_vec(ui.as_ref(), "recent_models"))
        .unwrap_or_default();

    UserAuxConfig {
        language,
        default_ui,
        bell_on_idle,
        hud_enabled,
        self_heal,
        self_heal_interval_secs,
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

fn lookup_u64(table: Option<&toml::Table>, key: &str) -> Option<u64> {
    let v = table?.get(key)?;
    v.as_integer()
        .and_then(|i| u64::try_from(i).ok())
        .filter(|&secs| secs > 0)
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

pub(super) fn apply_unset_path(base: &mut toml::Table, raw_path: &str, prefix: &str) -> ProfileResult<()> {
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

pub(super) fn prune_empty_tables_along_path(root: &mut toml::Table, dotted_path: &str) {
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
