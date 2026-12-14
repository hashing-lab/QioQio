//! Isolated-overlay-only promoter (`reflect apply`).
//!
//! Iron rules:
//! 1. **Physical builtin read-only lock**: refuses to write anywhere inside builtin `skills/`.
//! 2. **Reversible archival**: backs up any overwritten overlay file verbatim into
//!    `<overlay_dir>/.archive/<YYYYMMDD-HHMMSS>/` before atomic write+rename.
//! 3. **Safe path validation**: every skill/imprint/reference slug must pass single-segment
//!    validation (`[A-Za-z0-9_-]+`, zero traversal).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::interactive::distill::validate_skill_name;
use crate::interactive::skill_telemetry::{format_compact_stamp_utc, now_epoch_ms};
use super::proposals::{ValidatedReflectionOutcome, render_imprint_overlay_yaml};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApplyOverlayOutcome {
    pub overlay_dir: PathBuf,
    pub archive_dir: Option<PathBuf>,
    pub written_files: Vec<PathBuf>,
    pub skipped_ids: Vec<String>,
}

fn is_under_any_root(target: &Path, forbidden_roots: &[PathBuf]) -> bool {
    let canon_target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    forbidden_roots.iter().any(|root| {
        let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        canon_target == canon_root || canon_target.starts_with(&canon_root)
    })
}

fn write_atomic_with_backup(
    overlay_root: &Path,
    rel_path: &Path,
    content: &str,
    archive_stamp: &str,
    archive_used: &mut Option<PathBuf>,
) -> Result<PathBuf> {
    let dest = overlay_root.join(rel_path);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create overlay parent {}", parent.display()))?;
    }
    if dest.exists() {
        if std::fs::symlink_metadata(&dest)?.file_type().is_symlink() {
            bail!("refusing to overwrite symlink '{}'", dest.display());
        }
        let arch_root = overlay_root.join(".archive").join(archive_stamp);
        let backup_dest = arch_root.join(rel_path);
        if let Some(bp) = backup_dest.parent() {
            std::fs::create_dir_all(bp)?;
        }
        std::fs::copy(&dest, &backup_dest).with_context(|| {
            format!(
                "failed to archive previous overlay file '{}' -> '{}'",
                dest.display(),
                backup_dest.display()
            )
        })?;
        *archive_used = Some(arch_root);
    }
    let tmp = dest.with_extension("tmp");
    std::fs::write(&tmp, content.as_bytes())?;
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

/// Applies accepted proposals from `proposals_json_path` strictly into `overlay_dir`.
///
/// Fails closed if `overlay_dir` overlaps any `builtin_roots`.
pub fn apply_reflection_proposals(
    proposals_json_path: &Path,
    overlay_dir: &Path,
    builtin_roots: &[PathBuf],
    only_ids: &[String],
) -> Result<ApplyOverlayOutcome> {
    std::fs::create_dir_all(overlay_dir)
        .with_context(|| format!("failed to create isolated overlay dir {}", overlay_dir.display()))?;
    if is_under_any_root(overlay_dir, builtin_roots) {
        bail!(
            "refusing to write reflection overlays into read-only builtin skills root '{}'",
            overlay_dir.display()
        );
    }

    let raw = std::fs::read_to_string(proposals_json_path).with_context(|| {
        format!(
            "failed to read reflection proposals file '{}'",
            proposals_json_path.display()
        )
    })?;
    let outcome: ValidatedReflectionOutcome = serde_json::from_str(&raw).with_context(|| {
        format!(
            "failed to parse reflection proposals JSON '{}'",
            proposals_json_path.display()
        )
    })?;

    let filter: BTreeSet<&str> = only_ids.iter().map(String::as_str).collect();
    let matches_filter = |id: &str| filter.is_empty() || filter.contains(id);

    let stamp = format_compact_stamp_utc(now_epoch_ms());
    let mut archive_used: Option<PathBuf> = None;
    let mut written_files = Vec::new();
    let mut skipped_ids = Vec::new();

    for prop in outcome
        .accepted
        .trigger_patches
        .iter()
        .chain(outcome.accepted.new_imprints.iter())
    {
        if !matches_filter(&prop.proposal_id) {
            skipped_ids.push(prop.proposal_id.clone());
            continue;
        }
        let skill = validate_skill_name(&prop.target_skill)?;
        let card_id = validate_skill_name(&prop.imprint.id)?;
        let rel = PathBuf::from(&skill)
            .join("imprints")
            .join(format!("{card_id}.yaml"));
        let yaml = render_imprint_overlay_yaml(&prop.imprint)?;
        let written = write_atomic_with_backup(overlay_dir, &rel, &yaml, &stamp, &mut archive_used)?;
        written_files.push(written);
    }

    for prop in &outcome.accepted.skill_patches {
        if !matches_filter(&prop.proposal_id) {
            skipped_ids.push(prop.proposal_id.clone());
            continue;
        }
        let skill = validate_skill_name(&prop.skill_name)?;
        let rel = PathBuf::from(&skill).join("SKILL.md");
        let written =
            write_atomic_with_backup(overlay_dir, &rel, &prop.markdown, &stamp, &mut archive_used)?;
        written_files.push(written);
    }

    for prop in &outcome.accepted.resource_gaps {
        if !matches_filter(&prop.proposal_id) {
            skipped_ids.push(prop.proposal_id.clone());
            continue;
        }
        let skill = validate_skill_name(&prop.target_skill)?;
        let slug = validate_skill_name(&prop.reference_slug)?;
        let rel = PathBuf::from(&skill)
            .join("references")
            .join(format!("{slug}.md"));
        let written =
            write_atomic_with_backup(overlay_dir, &rel, &prop.markdown, &stamp, &mut archive_used)?;
        written_files.push(written);
    }

    Ok(ApplyOverlayOutcome {
        overlay_dir: overlay_dir.to_path_buf(),
        archive_dir: archive_used,
        written_files,
        skipped_ids,
    })
}
