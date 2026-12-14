//! Trusted isolated skill-overlay loading and imprint merging for `M02`.
//!
//! Keeps builtin `skills/` physically read-only while allowing operator-managed or
//! reflection-staged isolated overlay directories (`QIOQIO_SKILL_OVERLAY_DIR` /
//! `$QIOQIO_HOME/skill_overlays`) to:
//! 1. Override or add modular `imprints/*.yaml` cards for an existing builtin skill
//!    without forking its `SKILL.md` (matching `imprint.id` replaces in-place; new IDs append).
//! 2. Provide brand-new skills (`<overlay_root>/<skill_name>/SKILL.md`) or extra
//!    `references/*.md` appendices that remain trusted even when `quarantine_workspace_skills`
//!    quarantines untrusted target workspaces.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::imprints::{CompiledImprintRule, SkillImprintSpec, compile_skill_imprints};
use super::{ProgressiveSkillsConfig, SkillEntry};

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum OverlayImprintPayload {
    List(Vec<SkillImprintSpec>),
    Wrapped { imprints: Vec<SkillImprintSpec> },
    Single(Box<SkillImprintSpec>),
}

/// Parses one YAML file containing a bare list of `SkillImprintSpec`,
/// `{ imprints: [...] }`, or a single `SkillImprintSpec` object.
pub fn parse_imprint_yaml_file(path: &Path) -> Result<Vec<SkillImprintSpec>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    match yaml_serde::from_str::<OverlayImprintPayload>(&raw) {
        Ok(OverlayImprintPayload::List(items)) => Ok(items),
        Ok(OverlayImprintPayload::Wrapped { imprints }) => Ok(imprints),
        Ok(OverlayImprintPayload::Single(item)) => Ok(vec![*item]),
        Err(err) => Err(format!("parse {}: {err}", path.display())),
    }
}

/// Loads all sorted `*.yaml` / `*.yml` imprint files inside `<overlay_skill_dir>/imprints/`.
pub fn load_overlay_imprints_for_dir(overlay_skill_dir: &Path) -> Vec<SkillImprintSpec> {
    let imprints_dir = overlay_skill_dir.join("imprints");
    let Ok(canon_dir) = std::fs::canonicalize(&imprints_dir) else {
        return Vec::new();
    };
    if !canon_dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&canon_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
        })
        .collect();
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let Ok(canon_file) = std::fs::canonicalize(&file) else {
            continue;
        };
        if !canon_file.starts_with(&canon_dir) {
            continue;
        }
        match parse_imprint_yaml_file(&canon_file) {
            Ok(items) => out.extend(items),
            Err(err) => {
                tracing::warn!(path = %canon_file.display(), error = %err, "ignoring malformed overlay imprint YAML");
            }
        }
    }
    out
}

/// Merges `overlay_specs` onto `base_specs`: matching `id` replaces in-place (preserving
/// deterministic position), while unseen IDs append in order.
pub fn merge_imprint_specs(
    mut base_specs: Vec<SkillImprintSpec>,
    overlay_specs: Vec<SkillImprintSpec>,
) -> Vec<SkillImprintSpec> {
    for ov in overlay_specs {
        let trimmed_id = ov.id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        if let Some(pos) = base_specs.iter().position(|b| b.id.trim() == trimmed_id) {
            base_specs[pos] = ov;
        } else {
            base_specs.push(ov);
        }
    }
    base_specs
}

/// Loads all overlay imprints attached to `entry.overlay_dirs` (in root precedence order:
/// earlier overlay roots override later ones, and all overlay roots override `base_specs`).
pub(crate) fn merge_entry_overlay_imprints(
    entry: &SkillEntry,
    base_specs: Vec<SkillImprintSpec>,
) -> Vec<SkillImprintSpec> {
    if entry.overlay_dirs.is_empty() {
        return base_specs;
    }
    // Apply from lowest-priority overlay to highest-priority overlay so earlier `overlay_roots` win.
    let mut merged = base_specs;
    for ov_dir in entry.overlay_dirs.iter().rev() {
        let ov_specs = load_overlay_imprints_for_dir(ov_dir);
        if !ov_specs.is_empty() {
            merged = merge_imprint_specs(merged, ov_specs);
        }
    }
    merged
}

/// Shared pure loader used by both offline replay simulators (`qioqio-evals::imprint_sim`)
/// and verification tests so simulation uses the exact same discovery + overlay merge rules
/// as live `ProgressiveSkillsPlugin`.
pub fn load_compiled_imprints_with_overlays(
    skill_roots: &[PathBuf],
    overlay_roots: &[PathBuf],
    skill_filter: &[String],
) -> Vec<CompiledImprintRule> {
    let config = ProgressiveSkillsConfig {
        skill_roots: skill_roots.to_vec(),
        overlay_roots: overlay_roots.to_vec(),
        ..ProgressiveSkillsConfig::default()
    };
    let anchor = Path::new(".");
    let catalog = super::rules::discover_skills_with_options(
        anchor,
        anchor,
        &config,
        false,
        false,
        skill_roots,
    );
    let mut compiled = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let entries: Vec<&SkillEntry> = if skill_filter.is_empty() {
        catalog.skills.values().collect()
    } else {
        skill_filter
            .iter()
            .filter_map(|name| {
                catalog.skills.get(name).or_else(|| {
                    catalog
                        .skills
                        .values()
                        .find(|s| s.frontmatter.name.eq_ignore_ascii_case(name))
                })
            })
            .collect()
    };
    for entry in entries {
        let mut specs = entry.frontmatter.imprints.clone();
        specs.extend(super::enforcer::load_modular_imprint_files_pub(entry));
        let merged = merge_entry_overlay_imprints(entry, specs);
        for rule in compile_skill_imprints(&entry.frontmatter.name, &merged) {
            if seen_ids.insert(rule.spec.id.clone()) {
                compiled.push(rule);
            }
        }
    }
    compiled
}
