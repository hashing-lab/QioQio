//! `/curate` curator (v0.7.0): rubric-driven, reversible inspection of `.agents/skills/`
//! that fights Skill Rot without ever destroying a core asset.
//!
//! Four curator iron rules:
//! 1. **Physical read-only lock** — builtin skills and `pinned: true` skills are never
//!    modified, merged away, or archived.
//! 2. **Probation** — skills younger than 14 days with fewer than `skill_probation_uses`
//!    activations are exempt (only exact duplicates may be merged).
//! 3. **Rubric-first** — archive only on evidence: low win rate after probation, zombie
//!    (never/long unused), or near-duplicate triggers + description.
//! 4. **Never hard-delete** — archived skills are moved verbatim into
//!    `.agents/skills/.archive/<YYYYMMDD-HHMMSS>/<skill-name>/` and every run writes
//!    `.agents/skills/CURATOR_REPORT.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use qioqio_plugins::m02_progressive_skills::{SkillFrontmatter, parse_skill_md, sha256};
use qioqio_profiles::schema::EvolutionConfig;

use crate::interactive::distill_patch::USER_SKILLS_DIR;
use crate::interactive::skill_telemetry::{SkillStatsBook, age_days, format_compact_stamp_utc, format_rfc3339_utc};

pub const ARCHIVE_DIR: &str = ".archive";
pub const REPORT_FILE: &str = "CURATOR_REPORT.md";
/// New-skill protection window (days).
pub const PROBATION_DAYS: u64 = 14;
/// A skill untouched for this long is a zombie even if it once worked.
pub const ZOMBIE_IDLE_DAYS: u64 = 90;
/// Win rate floor once a skill leaves probation.
pub const LOW_WIN_RATE: f64 = 0.35;
/// Jaccard similarity over `description + triggers + tags` above which two skills are redundant.
pub const REDUNDANCY_JACCARD: f64 = 0.6;

/// How `/curate` was invoked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurateRequest {
    /// Bare `/curate`: scan, then ask for confirmation before touching anything.
    Preview,
    /// `/curate --dry-run`: report only, zero writes (not even telemetry).
    DryRun,
    /// `/curate --force`: apply immediately, bypassing the cooldown gate.
    Force,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepReason {
    Builtin,
    Pinned,
    Probation,
    Healthy,
}

impl KeepReason {
    pub fn is_protected(self) -> bool {
        matches!(self, KeepReason::Builtin | KeepReason::Pinned)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveReason {
    LowWinRate { uses: u64, wins: u64 },
    Zombie { uses: u64, age_days: u64 },
    /// Redundant with `target`; merged into it when `target` is editable, otherwise dropped.
    Redundant { target: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeGroup {
    pub keeper: String,
    /// SHA-256 of the keeper's `SKILL.md` when the plan was built (guards concurrent edits).
    pub keeper_sha256: String,
    pub absorbed: Vec<String>,
    /// Merged, refined four-keeping `SKILL.md` candidate for the keeper.
    pub candidate_md: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveAction {
    pub name: String,
    pub reason: ArchiveReason,
    /// SHA-256 of the `SKILL.md` when the plan was built.
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CuratorPlan {
    pub generated_at: String,
    pub archive_stamp: String,
    pub keeps: BTreeMap<String, KeepReason>,
    pub archives: Vec<ArchiveAction>,
    pub merges: Vec<MergeGroup>,
    pub skipped: BTreeMap<String, String>,
    pub report_md: String,
}

impl CuratorPlan {
    pub fn has_actions(&self) -> bool {
        !self.archives.is_empty() || !self.merges.is_empty()
    }

    pub fn archived_names(&self) -> Vec<String> {
        self.archives.iter().map(|a| a.name.clone()).collect()
    }
}

/// Result of applying a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurateOutcome {
    pub report_path: PathBuf,
    pub archived: Vec<String>,
    pub merged: Vec<String>,
    pub skipped_changed: Vec<String>,
}

/// Inputs of a curator scan.
pub struct CuratorInput<'a> {
    pub workdir: &'a Path,
    pub stats: &'a SkillStatsBook,
    pub cfg: &'a EvolutionConfig,
    pub builtin_dir: Option<&'a Path>,
    pub now_ms: u64,
}

struct Scanned {
    fm: SkillFrontmatter,
    sha256: String,
    body: String,
    is_builtin: bool,
    probation: bool,
    protected: bool,
}

fn stopword(tok: &str) -> bool {
    matches!(
        tok,
        "the" | "a" | "an" | "and" | "or" | "for" | "with" | "of" | "to" | "in" | "on" | "this"
            | "that" | "by" | "from" | "when" | "use" | "skill"
    )
}

fn similarity_tokens(fm: &SkillFrontmatter) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for word in fm.description.split(|c: char| !c.is_alphanumeric()) {
        let low = word.to_ascii_lowercase();
        if low.len() >= 2 && !stopword(&low) {
            set.insert(low);
        }
    }
    for phrase in fm.triggers.iter().chain(fm.tags.iter()) {
        let low = phrase.trim().to_ascii_lowercase();
        if !low.is_empty() {
            set.insert(low);
        }
    }
    set
}

/// Jaccard similarity of two token sets (`0.0` when either side is empty).
pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    inter / union
}

fn is_builtin(builtin_dir: Option<&Path>, dir: &Path, name: &str) -> bool {
    let Some(builtin) = builtin_dir else {
        return false;
    };
    if let (Ok(canon_skill), Ok(canon_builtin)) =
        (std::fs::canonicalize(dir), std::fs::canonicalize(builtin))
        && canon_skill.starts_with(&canon_builtin)
    {
        return true;
    }
    builtin.join(name).join("SKILL.md").is_file()
}

fn scan_skills(input: &CuratorInput<'_>) -> Result<(Vec<Scanned>, BTreeMap<String, String>)> {
    let root = input.workdir.join(USER_SKILLS_DIR);
    let mut scanned = Vec::new();
    let mut skipped = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok((scanned, skipped));
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if name == ARCHIVE_DIR || !dir.is_dir() {
            continue;
        }
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            skipped.insert(name, "symlinked skill directory (left untouched)".to_owned());
            continue;
        }
        if crate::interactive::distill::validate_skill_name(&name).is_err() {
            skipped.insert(name, "unsafe directory name (left untouched)".to_owned());
            continue;
        }
        let md_path = dir.join("SKILL.md");
        let Ok(raw) = std::fs::read_to_string(&md_path) else {
            skipped.insert(name, "missing SKILL.md".to_owned());
            continue;
        };
        let Ok((fm, body)) = parse_skill_md(&raw) else {
            skipped.insert(name, "malformed SKILL.md frontmatter".to_owned());
            continue;
        };
        let entry = input.stats.skills.get(&name);
        let created_ms = entry
            .filter(|e| e.created_epoch_ms > 0)
            .map(|e| e.created_epoch_ms)
            .or_else(|| {
                std::fs::metadata(&md_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| u64::try_from(d.as_millis()).unwrap_or(0))
            })
            .unwrap_or(0);
        let age = age_days(created_ms, input.now_ms).unwrap_or(0);
        let uses = entry.map(|e| e.uses).unwrap_or(0);
        let is_builtin = is_builtin(input.builtin_dir, &dir, &name);
        let pinned = fm.pinned;
        let probation = age < PROBATION_DAYS && uses < input.cfg.skill_probation_uses as u64;
        scanned.push(Scanned {
            sha256: sha256::sha256_hex(raw.as_bytes()),
            fm,
            body,
            is_builtin,
            probation,
            protected: is_builtin || pinned,
        });
    }
    Ok((scanned, skipped))
}

/// Builds the curator plan without touching the filesystem.
pub fn build_curator_plan(input: &CuratorInput<'_>) -> Result<CuratorPlan> {
    let (scanned, mut skipped) = scan_skills(input)?;
    let mut keeps: BTreeMap<String, KeepReason> = BTreeMap::new();
    let mut archives: Vec<ArchiveAction> = Vec::new();
    let mut tokens: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut candidates: Vec<&Scanned> = Vec::new();

    for skill in &scanned {
        let name = skill.fm.name.clone();
        tokens.insert(name.clone(), similarity_tokens(&skill.fm));
        if skill.is_builtin {
            keeps.insert(name, KeepReason::Builtin);
        } else if skill.fm.pinned {
            keeps.insert(name, KeepReason::Pinned);
        } else if skill.probation {
            keeps.insert(name, KeepReason::Probation);
            candidates.push(skill);
        } else {
            candidates.push(skill);
        }
    }

    // Rubric ① low win rate after probation, ② zombie.
    let mut rubric_archived: BTreeSet<String> = BTreeSet::new();
    for skill in &candidates {
        if skill.protected || skill.probation {
            continue;
        }
        let name = &skill.fm.name;
        let entry = input.stats.skills.get(name);
        let uses = entry.map(|e| e.uses).unwrap_or(0);
        let wins = entry.map(|e| e.verified_wins).unwrap_or(0);
        let idle_days = entry
            .filter(|e| e.last_used_epoch_ms > 0)
            .and_then(|e| age_days(e.last_used_epoch_ms, input.now_ms));
        let reason = if uses >= input.cfg.skill_probation_uses as u64
            && (wins as f64 / uses as f64) < LOW_WIN_RATE
        {
            Some(ArchiveReason::LowWinRate { uses, wins })
        } else if (uses == 0 && !skill.probation) || idle_days.is_some_and(|d| d >= ZOMBIE_IDLE_DAYS) {
            Some(ArchiveReason::Zombie {
                uses,
                age_days: idle_days.unwrap_or(0),
            })
        } else {
            None
        };
        if let Some(reason) = reason {
            rubric_archived.insert(name.clone());
            archives.push(ArchiveAction {
                name: name.clone(),
                reason,
                sha256: skill.sha256.clone(),
            });
        } else {
            keeps.insert(name.clone(), KeepReason::Healthy);
        }
    }

    // Rubric ③ redundancy: group survivors against the strongest editable keeper.
    let survivors: Vec<&Scanned> = candidates
        .iter()
        .copied()
        .filter(|s| !rubric_archived.contains(&s.fm.name))
        .collect();
    let strength = |s: &Scanned| {
        let e = input.stats.skills.get(&s.fm.name);
        (e.map(|e| e.win_rate().unwrap_or(0.0)).unwrap_or(0.0), e.map(|e| e.uses).unwrap_or(0))
    };
    let mut grouped: BTreeSet<String> = BTreeSet::new();
    let mut merges: Vec<MergeGroup> = Vec::new();
    for skill in &survivors {
        let name = skill.fm.name.clone();
        if grouped.contains(&name) {
            continue;
        }
        let mut cluster: Vec<&Scanned> = vec![skill];
        for other in &survivors {
            if other.fm.name == name || grouped.contains(&other.fm.name) || other.protected {
                continue;
            }
            // Probation skills only merge on exact synonyms (identical token sets).
            let pair_threshold = if skill.probation || other.probation { 1.0 } else { REDUNDANCY_JACCARD };
            if jaccard(&tokens[&name], &tokens[&other.fm.name]) >= pair_threshold {
                cluster.push(other);
            }
        }
        if cluster.len() < 2 {
            continue;
        }
        // Keeper: editable, strongest; protected skills can never be merged into.
        let mut editable: Vec<&Scanned> = cluster.iter().copied().filter(|s| !s.protected).collect();
        editable.sort_by(|a, b| {
            strength(b)
                .0
                .total_cmp(&strength(a).0)
                .then_with(|| strength(b).1.cmp(&strength(a).1))
                .then_with(|| a.fm.name.cmp(&b.fm.name))
        });
        for member in &cluster {
            grouped.insert(member.fm.name.clone());
        }
        let Some(keeper) = editable.first().copied() else {
            continue;
        };
        let absorbed: Vec<&Scanned> = cluster
            .iter()
            .copied()
            .filter(|s| s.fm.name != keeper.fm.name)
            .collect();
        if absorbed.is_empty() {
            continue;
        }
        let absorbed_names: Vec<String> = absorbed.iter().map(|s| s.fm.name.clone()).collect();
        let candidate = merge_candidate(keeper, &absorbed);
        for member in &absorbed {
            archives.push(ArchiveAction {
                name: member.fm.name.clone(),
                reason: ArchiveReason::Redundant {
                    target: keeper.fm.name.clone(),
                },
                sha256: member.sha256.clone(),
            });
            keeps.remove(&member.fm.name);
        }
        merges.push(MergeGroup {
            keeper: keeper.fm.name.clone(),
            keeper_sha256: keeper.sha256.clone(),
            absorbed: absorbed_names,
            candidate_md: candidate,
        });
    }
    for survivor in &survivors {
        if !grouped.contains(&survivor.fm.name) && !keeps.contains_key(&survivor.fm.name) {
            keeps.insert(survivor.fm.name.clone(), KeepReason::Healthy);
        }
    }
    for name in rubric_archived {
        keeps.remove(&name);
    }
    skipped.retain(|name, _| !keeps.contains_key(name) && !archives.iter().any(|a| &a.name == name));

    let archive_stamp = format_compact_stamp_utc(input.now_ms);
    let generated_at = format_rfc3339_utc(input.now_ms);
    let report_md = render_report(&CuratorPlan {
        generated_at: generated_at.clone(),
        archive_stamp: archive_stamp.clone(),
        keeps: keeps.clone(),
        archives: archives.clone(),
        merges: merges.clone(),
        skipped: skipped.clone(),
        report_md: String::new(),
    });
    Ok(CuratorPlan {
        generated_at,
        archive_stamp,
        keeps,
        archives,
        merges,
        skipped,
        report_md,
    })
}

fn merge_candidate(keeper: &Scanned, absorbed: &[&Scanned]) -> String {
    let mut fm = keeper.fm.clone();
    for member in absorbed {
        for t in &member.fm.triggers {
            if !fm.triggers.contains(t) {
                fm.triggers.push(t.clone());
            }
        }
        for t in &member.fm.tags {
            if !fm.tags.contains(t) {
                fm.tags.push(t.clone());
            }
        }
        for (k, v) in &member.fm.appendices {
            fm.appendices.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    let yaml = yaml_serde::to_string(&fm).unwrap_or_default();
    let yaml = yaml.trim().trim_start_matches("---").trim();
    let mut existing: BTreeSet<String> = keeper.body.lines().map(|l| l.trim().to_owned()).collect();
    let mut body = keeper.body.trim_end().to_owned();
    for member in absorbed {
        let _ = write!(body, "\n\n## Merged from `{}`\n", member.fm.name);
        let mut added = 0;
        for line in member.body.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || !existing.insert(t.to_owned()) {
                continue;
            }
            let _ = writeln!(body, "{t}");
            added += 1;
        }
        if added == 0 {
            body.truncate(body.rfind("\n\n## Merged from").unwrap_or(body.len()));
        }
    }
    format!("---\n{yaml}\n---\n\n{body}\n")
}

fn reason_text(reason: &ArchiveReason) -> String {
    match reason {
        ArchiveReason::LowWinRate { uses, wins } => {
            format!("low win rate after probation: {wins}/{uses} verified (< {LOW_WIN_RATE:.2})")
        }
        ArchiveReason::Zombie { uses, age_days } => {
            if *uses == 0 {
                "zombie: never activated after the 14-day probation".to_owned()
            } else {
                format!("zombie: idle for {age_days} days (>= {ZOMBIE_IDLE_DAYS})")
            }
        }
        ArchiveReason::Redundant { target } => {
            format!("redundant with `{target}` (triggers/description overlap); merged into it")
        }
    }
}

fn keep_text(reason: KeepReason) -> &'static str {
    match reason {
        KeepReason::Builtin => "protected: built-in skill (read-only)",
        KeepReason::Pinned => "protected: `pinned: true` (read-only)",
        KeepReason::Probation => "probation: young skill with too few uses to judge",
        KeepReason::Healthy => "healthy",
    }
}

/// Markdown audit report for one curator run (bilingual headers are added by the UI layer).
pub fn render_report(plan: &CuratorPlan) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Curator Report");
    let _ = writeln!(out, "\nGenerated: {} (UTC) · archive stamp: `{}`", plan.generated_at, plan.archive_stamp);
    let _ = writeln!(
        out,
        "\n**Summary**: {} merged · {} archived · {} kept · {} skipped",
        plan.merges.len(),
        plan.archives.len(),
        plan.keeps.len(),
        plan.skipped.len()
    );
    let _ = writeln!(out, "\n## Merged");
    if plan.merges.is_empty() {
        let _ = writeln!(out, "\n(none)");
    }
    for group in &plan.merges {
        let _ = writeln!(out, "\n- `{}` ⇐ {}", group.keeper, group.absorbed.iter().map(|a| format!("`{a}`")).collect::<Vec<_>>().join(", "));
    }
    let _ = writeln!(out, "\n## Archived (reversible)");
    if plan.archives.is_empty() {
        let _ = writeln!(out, "\n(none)");
    }
    for action in &plan.archives {
        let _ = writeln!(out, "\n- `{}` — {}", action.name, reason_text(&action.reason));
    }
    let _ = writeln!(out, "\n## Kept / protected / probation-exempt");
    if plan.keeps.is_empty() {
        let _ = writeln!(out, "\n(none)");
    }
    for (name, reason) in &plan.keeps {
        let _ = writeln!(out, "\n- `{name}` — {}", keep_text(*reason));
    }
    let _ = writeln!(out, "\n## Skipped");
    if plan.skipped.is_empty() {
        let _ = writeln!(out, "\n(none)");
    }
    for (name, why) in &plan.skipped {
        let _ = writeln!(out, "\n- `{name}` — {why}");
    }
    let _ = writeln!(
        out,
        "\n## Restore\n\nNothing is deleted. To restore an archived skill:\n\n```sh\nmv {USER_SKILLS_DIR}/{ARCHIVE_DIR}/{}<skill-name> {USER_SKILLS_DIR}/<skill-name>\n```",
        plan.archive_stamp
    );
    out
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn archive_one(root: &Path, stamp: &str, name: &str) -> Result<PathBuf> {
    let src = root.join(name);
    let dest_dir = root.join(ARCHIVE_DIR).join(stamp);
    std::fs::create_dir_all(&dest_dir)?;
    let dest = dest_dir.join(name);
    if dest.exists() {
        bail!("archive destination already exists: {}", dest.display());
    }
    std::fs::rename(&src, &dest)
        .with_context(|| format!("archive {} -> {}", src.display(), dest.display()))?;
    Ok(dest)
}

/// Applies a plan: merged candidates are written first, then archived directories are moved
/// verbatim, then the report is written. Skills whose `SKILL.md` changed since the plan was
/// built are skipped (never clobbered). Nothing is ever hard-deleted.
pub fn apply_curator_plan(
    workdir: &Path,
    plan: &CuratorPlan,
    stats: &mut SkillStatsBook,
    now_ms: u64,
) -> Result<CurateOutcome> {
    let root = workdir.join(USER_SKILLS_DIR);
    let mut skipped_changed = Vec::new();
    let mut merged = Vec::new();
    let sha_of = |name: &str| -> Option<String> {
        std::fs::read(root.join(name).join("SKILL.md"))
            .ok()
            .map(|b| sha256::sha256_hex(&b))
    };
    for group in &plan.merges {
        if sha_of(&group.keeper).as_deref() != Some(group.keeper_sha256.as_str()) {
            skipped_changed.push(group.keeper.clone());
            continue;
        }
        write_atomic(&root.join(&group.keeper).join("SKILL.md"), &group.candidate_md)
            .with_context(|| format!("write merged candidate for {}", group.keeper))?;
        merged.push(group.keeper.clone());
    }
    let mut archived = Vec::new();
    for action in &plan.archives {
        if sha_of(&action.name).as_deref() != Some(action.sha256.as_str()) {
            skipped_changed.push(action.name.clone());
            continue;
        }
        archive_one(&root, &plan.archive_stamp, &action.name)?;
        archived.push(action.name.clone());
    }
    let report_path = root.join(REPORT_FILE);
    write_atomic(&report_path, &plan.report_md)?;
    stats.remove_skills(archived.iter().map(String::as_str));
    let kept: Vec<String> = plan.keeps.keys().cloned().chain(merged.iter().cloned()).collect();
    stats.mark_curated(kept.iter().map(String::as_str), now_ms);
    Ok(CurateOutcome {
        report_path,
        archived,
        merged,
        skipped_changed,
    })
}
