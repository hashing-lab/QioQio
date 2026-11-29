//! `/distill` Patch mode (v0.7.0): repair an activated custom skill in place instead of
//! spawning a duplicate, preview the change as a unified diff, and strip repo paths /
//! external script invocations when distilling from an untrusted repository.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use regex::{Captures, Regex};
use qioqio_plugins::m02_progressive_skills::parse_skill_md;
use qioqio_profiles::schema::EvolutionConfig;

use crate::interactive::distill::RecoveryTrace;
use crate::policy::SecretRedactor;

/// Project-local user skill directory the patch flow is allowed to modify.
pub const USER_SKILLS_DIR: &str = ".agents/skills";

/// Canonical four-section order of a distilled `SKILL.md` body.
pub const SKILL_SECTIONS: [&str; 4] = ["When to Use", "Procedure", "Pitfalls", "Verification"];

/// Which `/distill` mode applies to the latest verified recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DistillPlan {
    /// Fall back to creating a new skill; `reason` explains why Patch mode was not entered.
    Create { reason: &'static str },
    /// Patch the activated custom skill at `skill_md_path` (current on-disk `original`).
    Patch {
        skill_name: String,
        skill_md_path: PathBuf,
        original: String,
    },
}

/// Pending `/distill` Patch confirmation awaiting explicit host-side user approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSkillPatch {
    pub skill_name: String,
    pub target_path: PathBuf,
    /// On-disk content the diff was computed against; a mismatch at confirm time aborts.
    pub original_markdown: String,
    pub patched_markdown: String,
    /// Unified diff `original_markdown -> patched_markdown`.
    pub diff_preview: String,
    /// Present when untrusted-repo sanitization removed repo paths or script calls.
    pub sanitized_count: usize,
}

/// A user-authored, non-read-only skill: lives under `<workdir>/.agents/skills/<name>/`,
/// is not `pinned: true`, and is not a builtin skill (by path or by name).
pub fn is_patchable_custom_skill(
    workdir: &Path,
    builtin_dir: Option<&Path>,
    skill_md_path: &Path,
) -> bool {
    let Ok(canon_skill) = std::fs::canonicalize(skill_md_path) else {
        return false;
    };
    let Ok(canon_user_root) = std::fs::canonicalize(workdir.join(USER_SKILLS_DIR)) else {
        return false;
    };
    if !canon_skill.starts_with(&canon_user_root) {
        return false;
    }
    if let Some(builtin) = builtin_dir {
        if let Ok(canon_builtin) = std::fs::canonicalize(builtin)
            && canon_skill.starts_with(&canon_builtin)
        {
            return false;
        }
        // A project skill shadowing a builtin name is treated as builtin (protected).
        let name = canon_skill
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if builtin.join(name).join("SKILL.md").is_file() {
            return false;
        }
    }
    match std::fs::symlink_metadata(skill_md_path) {
        Ok(meta) if meta.file_type().is_symlink() => false,
        Ok(meta) if !meta.is_file() => false,
        Err(_) => false,
        Ok(_) => match std::fs::read_to_string(skill_md_path) {
            Ok(raw) => match parse_skill_md(&raw) {
                Ok((fm, _)) => !fm.pinned,
                Err(_) => false,
            },
            Err(_) => false,
        },
    }
}

/// Decides between Patch and Create for `trace`.
///
/// Patch applies when the recovery turn activated a patchable custom skill and still needed
/// at least `min_failed_attempts_for_distill` tool errors / verification retries before
/// passing. The most recently activated qualifying skill wins.
pub fn plan_distill_mode(
    trace: &RecoveryTrace,
    cfg: &EvolutionConfig,
    workdir: &Path,
    builtin_dir: Option<&Path>,
) -> DistillPlan {
    if !cfg.distill_on_verified_recovery {
        return DistillPlan::Create {
            reason: "distill_on_verified_recovery disabled",
        };
    }
    if trace.failed_attempts < cfg.min_failed_attempts_for_distill {
        return DistillPlan::Create {
            reason: "below min_failed_attempts_for_distill",
        };
    }
    for name in trace.activated_skills.iter().rev() {
        // Skill names come from model-issued tool arguments: validate before path-joining.
        if crate::interactive::distill::validate_skill_name(name).is_err() {
            continue;
        }
        let path = workdir.join(USER_SKILLS_DIR).join(name).join("SKILL.md");
        if is_patchable_custom_skill(workdir, builtin_dir, &path)
            && let Ok(original) = std::fs::read_to_string(&path)
        {
            return DistillPlan::Patch {
                skill_name: name.clone(),
                skill_md_path: path,
                original,
            };
        }
    }
    DistillPlan::Create {
        reason: "no activated patchable custom skill",
    }
}

/// Normalized comparison key for a markdown list item (case/whitespace/marker insensitive).
fn item_key(line: &str) -> String {
    let trimmed = line.trim();
    let stripped = trimmed
        .trim_start_matches(['-', '*', '+'])
        .trim_start()
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches(['.', ')'])
        .trim_start();
    stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_heading(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') && t[1..].starts_with(['#', ' '])
}

fn section_index(heading: &str) -> Option<usize> {
    let t = heading.trim();
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if hashes != 2 {
        return None;
    }
    let name = t.trim_start_matches('#').trim();
    SKILL_SECTIONS
        .iter()
        .position(|s| s.eq_ignore_ascii_case(name) || name.to_ascii_lowercase().replace('_', " ") == s.to_ascii_lowercase())
}

fn bullet(item: &str) -> String {
    let t = item.trim();
    let stripped = t
        .trim_start_matches(['-', '*', '+'])
        .trim_start()
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches(['.', ')'])
        .trim_start();
    format!("- {}", if stripped.is_empty() { t } else { stripped })
}

/// Merges the distilled additions into `original_body` in place: present sections gain the
/// new (non-duplicate) items at their end, missing sections are appended in canonical
/// order. Untouched lines keep their exact text so the diff stays minimal.
pub fn merge_skill_bodies(original_body: &str, additions: [&[String]; 4]) -> String {
    let mut lines: Vec<String> = original_body.lines().map(str::to_owned).collect();
    let headings: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| is_heading(l))
        .map(|(i, _)| i)
        .collect();
    let mut present: [Option<(usize, usize)>; 4] = [None; 4];
    for (pos, &h) in headings.iter().enumerate() {
        if let Some(key) = section_index(&lines[h]) && present[key].is_none() {
            let next = headings.get(pos + 1).copied().unwrap_or(lines.len());
            present[key] = Some((h + 1, next));
        }
    }

    // Insert into existing sections from the bottom up so earlier indices stay valid.
    for key in (0..4).rev() {
        let items = additions[key];
        if items.is_empty() {
            continue;
        }
        let Some((start, end)) = present[key] else {
            continue;
        };
        let existing: Vec<String> = lines[start..end].iter().map(|l| item_key(l)).collect();
        let mut fresh: Vec<String> = Vec::new();
        for item in items {
            let candidate = bullet(item);
            let k = item_key(&candidate);
            if !k.is_empty() && !existing.contains(&k) && !fresh.iter().any(|f| item_key(f) == k) {
                fresh.push(candidate);
            }
        }
        if fresh.is_empty() {
            continue;
        }
        let insert_at = (start..end)
            .rev()
            .find(|&i| !lines[i].trim().is_empty())
            .map_or(start, |i| i + 1);
        let mut block = Vec::new();
        if insert_at > start && !lines[insert_at - 1].trim().is_empty() {
            block.push(String::new());
        }
        block.extend(fresh);
        let n = block.len();
        lines.splice(insert_at..insert_at, block);
        // Every span at or after the insertion point shifts by the inserted length.
        for span in present.iter_mut().flatten() {
            if span.0 >= insert_at {
                span.0 += n;
                span.1 += n;
            }
        }
    }

    for (key, items) in additions.iter().enumerate() {
        if items.is_empty() || present[key].is_some() {
            continue;
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!("## {}", SKILL_SECTIONS[key]));
        lines.push(String::new());
        let mut seen: Vec<String> = Vec::new();
        for item in *items {
            let candidate = bullet(item);
            let k = item_key(&candidate);
            if !k.is_empty() && !seen.contains(&k) {
                seen.push(k);
                lines.push(candidate);
            }
        }
    }

    let mut out = lines.join("\n");
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Extracts the raw YAML frontmatter block (`---` … `---`) with LF-normalised line endings,
/// using the same closing-delimiter rule as M02's `parse_skill_md`.
pub fn raw_frontmatter(md: &str) -> Option<String> {
    let normalized = md.replace("\r\n", "\n");
    let mut lines = normalized.split_inclusive('\n');
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut yaml = String::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(format!("---\n{yaml}---"));
        }
        yaml.push_str(line);
    }
    None
}

/// Builds the incrementally patched `SKILL.md`: frontmatter preserved byte-for-byte,
/// four-section body merged with the new pitfalls / procedure / verification steps.
/// Returns the patched markdown and the number of items actually added.
pub fn build_patched_skill_md(
    original: &str,
    trace: &RecoveryTrace,
    redactor: &SecretRedactor,
) -> Result<(String, usize)> {
    let (fm, body) = parse_skill_md(original)
        .map_err(|e| anyhow::anyhow!("original SKILL.md failed M02 frontmatter check: {e}"))?;
    let frontmatter = raw_frontmatter(original).unwrap_or_default();
    if frontmatter.is_empty() {
        bail!("original SKILL.md has no YAML frontmatter block");
    }
    let additions: [&[String]; 4] = [
        &[format!(
            "Also applies after a recovery like turn {}: {}",
            trace.turn_index,
            redactor.redact_str(&trace.prompt)
        )],
        &trace.recovery_steps,
        &trace.failed_steps,
        &trace.verification_steps,
    ];
    let merged = merge_skill_bodies(&body, additions);
    let added = merged
        .lines()
        .count()
        .saturating_sub(body.lines().count());
    let full = redactor.redact_str(&format!("{frontmatter}\n\n{merged}"));
    let (patched_fm, _) = parse_skill_md(&full)
        .map_err(|e| anyhow::anyhow!("patched SKILL.md failed M02 frontmatter check: {e}"))?;
    if patched_fm.name != fm.name {
        bail!("patched SKILL.md name '{}' diverges from '{}'", patched_fm.name, fm.name);
    }
    Ok((full, added))
}

/// Line-based unified diff (`--- a/<path>` / `+++ b/<path>` with `@@` hunks). Falls back to a
/// whole-file replace hunk for pathologically large inputs so memory stays bounded.
pub fn unified_diff(old: &str, new: &str, path: &str, context: usize) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut out = String::new();
    let _ = writeln!(out, "--- a/{path}");
    let _ = writeln!(out, "+++ b/{path}");
    if old == new {
        return out;
    }
    let cells = (a.len() as u128) * (b.len() as u128);
    let ops = if cells <= 4_000_000 {
        lcs_ops(&a, &b)
    } else {
        let mut ops = Vec::with_capacity(a.len() + b.len());
        ops.extend((0..a.len()).map(Op::Del));
        ops.extend((0..b.len()).map(Op::Add));
        ops
    };
    write_hunks(&mut out, &ops, &a, &b, context);
    out
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Keep(usize),
    Del(usize),
    Add(usize),
}

fn lcs_ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    let n = a.len();
    let m = b.len();
    // LCS length table (row-major, (n+1) x (m+1)), built from the end.
    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if a[i] == b[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push(Op::Keep(i));
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            ops.push(Op::Del(i));
            i += 1;
        } else {
            ops.push(Op::Add(j));
            j += 1;
        }
    }
    while i < n {
        ops.push(Op::Del(i));
        i += 1;
    }
    while j < m {
        ops.push(Op::Add(j));
        j += 1;
    }
    ops
}

fn write_hunks(out: &mut String, ops: &[Op], a: &[&str], b: &[&str], context: usize) {
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| !matches!(op, Op::Keep(_)))
        .map(|(i, _)| i)
        .collect();
    let mut idx = 0;
    while idx < changed.len() {
        let start = changed[idx].saturating_sub(context);
        let mut end = (changed[idx] + context + 1).min(ops.len());
        while idx + 1 < changed.len() && changed[idx + 1] <= end + context {
            idx += 1;
            end = (changed[idx] + context + 1).min(ops.len());
        }
        idx += 1;
        let (mut a_start, mut b_start, mut a_len, mut b_len) = (0usize, 0usize, 0usize, 0usize);
        for op in &ops[..start] {
            match op {
                Op::Keep(_) => {
                    a_start += 1;
                    b_start += 1;
                }
                Op::Del(_) => a_start += 1,
                Op::Add(_) => b_start += 1,
            }
        }
        for op in &ops[start..end] {
            match op {
                Op::Keep(_) => {
                    a_len += 1;
                    b_len += 1;
                }
                Op::Del(_) => a_len += 1,
                Op::Add(_) => b_len += 1,
            }
        }
        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            format_range(a_start, a_len),
            format_range(b_start, b_len)
        );
        for op in &ops[start..end] {
            match op {
                Op::Keep(i) => {
                    let _ = writeln!(out, " {}", a[*i]);
                }
                Op::Del(i) => {
                    let _ = writeln!(out, "-{}", a[*i]);
                }
                Op::Add(j) => {
                    let _ = writeln!(out, "+{}", b[*j]);
                }
            }
        }
    }
}

fn format_range(zero_based_start: usize, len: usize) -> String {
    let mut start = zero_based_start + 1;
    if len == 0 {
        start = start.saturating_sub(1);
    }
    match len {
        1 => start.to_string(),
        _ => format!("{start},{len}"),
    }
}

/// Untrusted-repo persistence-poisoning sanitizer: strips concrete repository paths and
/// external executable script invocations from distilled markdown. Secrets are handled
/// separately by `SecretRedactor`.
pub struct UntrustedSanitizer {
    url: Regex,
    abs_path: Regex,
    rel_path: Regex,
    remote_exec: Regex,
    script_call: Regex,
    script_token: Regex,
}

/// Leading token boundary (start of line or a delimiter); captured so it survives replacement.
/// The `regex` crate has no look-around, so boundaries are matched and re-emitted explicitly.
const LEAD: &str = r#"(^|[\s(\[{<\"'`:=,;|])"#;
/// Trailing token boundary (end of line or a delimiter).
const TRAIL: &str = r#"($|[\s)\]}>\"'`=,;|.!?)])"#;

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("distill sanitizer regex must compile")
}

fn replace_count(text: &mut String, re: &Regex, make: impl Fn(&Captures<'_>) -> String) -> usize {
    let hits = re.captures_iter(text).count();
    if hits > 0 {
        *text = re.replace_all(text, |caps: &Captures<'_>| make(caps)).into_owned();
    }
    hits
}

fn keep_lead(placeholder: &str) -> impl Fn(&Captures<'_>) -> String + '_ {
    // LEAD + body: the whole path/script body is replaced, the boundary is kept.
    move |caps: &Captures<'_>| format!("{}{placeholder}", &caps[1])
}

fn keep_lead_trail<'a>(placeholder: &'a str) -> impl Fn(&Captures<'_>) -> String + 'a {
    // LEAD + body + TRAIL: both boundaries are kept around the placeholder.
    move |caps: &Captures<'_>| format!("{}{placeholder}{}", &caps[1], &caps[3])
}

impl UntrustedSanitizer {
    pub fn new() -> Self {
        Self {
            url: compile(r#"(?i)\bhttps?://[^\s<>()\[\]{}'"`]+"#),
            abs_path: compile(&format!(r"(?im){LEAD}(~?/(?:[\w.\-@+]+/)+[\w.\-@+]+)")),
            rel_path: compile(&format!(
                r"(?im){LEAD}((?:(?:\.{{1,2}}/)(?:[A-Za-z0-9_\-\[\]*?]+/)*|(?:[A-Za-z0-9_\-\[\]*?]+/)+)[A-Za-z0-9_\-\[\]*?]+\.[A-Za-z0-9]{{1,8}}){TRAIL}"
            )),
            remote_exec: compile(
                r"(?i)\b(?:curl|wget)\b[^\n|]*\|\s*(?:sudo\s+)?(?:ba|z|da)?sh\b",
            ),
            script_call: compile(
                r"(?i)\b(?:bash|zsh|dash|ksh|source|python[0-9.]*|node|npx|bun|deno|perl|ruby|php|powershell|pwsh)\s+(?:-\S+\s+)*\S+",
            ),
            script_token: compile(&format!(
                r"(?im){LEAD}([\w\-]*\.(?:sh|bash|zsh|py|py3|js|mjs|cjs|ts|rb|pl|php|ps1|bat|cmd|exe|dll|so))\b{TRAIL}"
            )),
        }
    }

    /// Returns the sanitized markdown and the number of redactions applied. Idempotent:
    /// running it again on its own output changes nothing.
    pub fn sanitize(&self, md: &str) -> (String, usize) {
        let mut text = md.to_owned();
        let plain = |placeholder: &'static str| {
            move |caps: &Captures<'_>| {
                let _ = caps;
                placeholder.to_owned()
            }
        };
        let mut count = 0usize;
        count += replace_count(&mut text, &self.url, plain("<url>"));
        count += replace_count(&mut text, &self.abs_path, keep_lead("<abs-path>"));
        count += replace_count(&mut text, &self.rel_path, keep_lead_trail("<repo-path>"));
        count += replace_count(&mut text, &self.remote_exec, plain("<remote-script-exec>"));
        count += replace_count(&mut text, &self.script_call, plain("<external-script-call>"));
        count += replace_count(&mut text, &self.script_token, keep_lead_trail("<script>"));
        (text, count)
    }
}

impl Default for UntrustedSanitizer {
    fn default() -> Self {
        Self::new()
    }
}

/// Final safety check before any distilled markdown is written: it must parse, keep the
/// expected `name`, and (when `untrusted`) carry no concrete repo path or script call.
pub fn validate_distilled_output(md: &str, expected_name: &str, untrusted: bool) -> Result<()> {
    let (fm, _) = parse_skill_md(md)
        .map_err(|e| anyhow::anyhow!("distilled SKILL.md failed M02 frontmatter check: {e}"))?;
    if fm.name != expected_name {
        bail!("distilled SKILL.md name '{}' does not match '{expected_name}'", fm.name);
    }
    if untrusted {
        let sanitizer = UntrustedSanitizer::new();
        let (_, residual) = sanitizer.sanitize(md);
        if residual > 0 {
            bail!("untrusted distill output still carries {residual} repo path(s)/script call(s)");
        }
    }
    Ok(())
}
