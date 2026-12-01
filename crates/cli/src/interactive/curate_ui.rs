//! Plain-text & protocol preview formatters for the v0.7.0 evolution loop
//! (`/curate` confirmation and `/distill` skill patch previews).

use std::fmt::Write as _;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::curate::CuratorPlan;
use crate::interactive::distill_patch::PendingSkillPatch;

/// Short bilingual action summary shown above the full report (`Archive:` / `Merge:` / `Keep:`).
pub fn format_curate_summary(plan: &CuratorPlan, locale: Locale) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        tr(locale, TextKey::CuratePlanArchivedFmt)
            .replace("{names}", &plan.archived_names().join(", "))
    );
    if plan.merges.is_empty() {
        let _ = writeln!(
            out,
            "{}",
            tr(locale, TextKey::CuratePlanMergedFmt).replace("{group}", "(none)")
        );
    }
    for group in &plan.merges {
        let _ = writeln!(
            out,
            "{}",
            tr(locale, TextKey::CuratePlanMergedFmt).replace(
                "{group}",
                &format!("{} <= {}", group.keeper, group.absorbed.join(", "))
            )
        );
    }
    let _ = writeln!(
        out,
        "{}",
        tr(locale, TextKey::CuratePlanKeptFmt).replace("{count}", &plan.keeps.len().to_string())
    );
    out.trim_end().to_owned()
}

/// Preview of a curator plan (used by `UiController` and `--ui plain`).
pub fn format_curate_preview_plain(plan: &CuratorPlan, locale: Locale) -> String {
    format!(
        "=== {} ===\n{}\n\n{}\n{}",
        tr(locale, TextKey::CuratePreviewTitle),
        format_curate_summary(plan, locale),
        plan.report_md.trim_end(),
        tr(locale, TextKey::CurateModalFooter)
    )
}

/// Preview of a `/distill` Patch (used by `UiController` and `--ui plain`).
pub fn format_skill_patch_preview_plain(pending: &PendingSkillPatch, locale: Locale) -> String {
    let mut out = format!(
        "=== {} ({}) ===\n",
        tr(locale, TextKey::DistillPatchTitle),
        pending.target_path.display()
    );
    if pending.sanitized_count > 0 {
        let _ = writeln!(
            out,
            "{}",
            tr(locale, TextKey::DistillUntrustedSanitizedFmt)
                .replace("{count}", &pending.sanitized_count.to_string())
                .trim()
        );
    }
    let _ = writeln!(out, "{}", pending.diff_preview.trim_end());
    let _ = writeln!(out, "{}", tr(locale, TextKey::DistillPatchModalFooter));
    out.trim_end().to_owned()
}
