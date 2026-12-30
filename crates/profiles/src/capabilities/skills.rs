//! Local-first Skill discovery, precedence, enable/disable state, CRUD, and external copying.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    CapabilityError, CapabilityResult, CapabilityScope, CapabilitySourceKind, ConflictPolicy,
    ensure_contained_under, now_unix_ms, resolve_user_home, sanitize_slug, sha256_hex,
    unique_slug_with, write_atomic, write_private_atomic,
};

pub const SKILL_SOURCE_SIDECAR_FILE: &str = ".qioqio-source.json";
pub const SKILL_STATE_FILE: &str = "skill-state.json";

/// Upstream or import provenance persisted beside a QioQio-managed `SKILL.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSourceSidecar {
    /// `"github_repo"` | `"git_repo"` | `"https_url"` | `"local_import"` | `"zip_import"` | `"external_copy"` | `"manual"`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_url: Option<String>,
    #[serde(default)]
    pub installed_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

/// Enable/disable state persisted in `$QIOQIO_HOME/skill-state.json` without mutating external dirs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillStateDoc {
    pub version: u32,
    pub global_disabled: BTreeSet<String>,
    pub project_disabled: BTreeMap<String, BTreeSet<String>>,
}

/// Full metadata for one discovered Skill across Project, Global, and External roots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillEntry {
    /// Stable UI/API key distinguishing same-name entries across scopes/sources.
    pub key: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<CapabilityScope>,
    pub source_kind: CapabilitySourceKind,
    pub source_label: String,
    pub read_only: bool,
    pub enabled: bool,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub content_hash: String,
    pub has_references: bool,
    pub has_scripts: bool,
    #[serde(default)]
    pub extra_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<SkillSourceSidecar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
}

/// Candidate skill discovered inside an import source (folder, zip, or remote repo) before installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCandidate {
    pub slug: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Relative path inside the import source (`.` for root skill).
    pub rel_path: String,
    pub markdown_preview: String,
    #[serde(default)]
    pub extra_files: Vec<String>,
    pub already_exists: bool,
    pub source_hint: String,
}

/// Parsed YAML frontmatter subset (`name`, `description`, `version`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedSkillFrontmatter {
    pub name: String,
    pub description: String,
    pub version: Option<String>,
}

fn is_yaml_block_scalar_indicator(val: &str) -> bool {
    matches!(val, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

/// Extracts `name`, `description`, and optional `version` from YAML frontmatter.
#[must_use]
pub fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> ParsedSkillFrontmatter {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut version: Option<String> = None;
    let mut in_multiline_desc = false;
    let mut desc_lines: Vec<String> = Vec::new();
    let mut lines = raw.lines();
    if lines.next().is_some_and(|l| l.trim() == "---") {
        for line in lines {
            let trimmed = line.trim();
            if trimmed == "---" {
                break;
            }
            if in_multiline_desc {
                let is_indented = line.starts_with(' ') || line.starts_with('\t');
                if trimmed.is_empty() {
                    continue;
                }
                if is_indented {
                    desc_lines.push(trimmed.to_owned());
                    continue;
                }
                in_multiline_desc = false;
            }
            if let Some(val) = trimmed.strip_prefix("name:") {
                let clean = val.trim().trim_matches('"').trim_matches('\'');
                if !clean.is_empty() {
                    name = Some(clean.to_owned());
                }
            } else if let Some(val) = trimmed.strip_prefix("description:") {
                let val_trimmed = val.trim();
                if is_yaml_block_scalar_indicator(val_trimmed) {
                    in_multiline_desc = true;
                    desc_lines.clear();
                } else {
                    let clean = val_trimmed.trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        description = Some(clean.to_owned());
                    }
                }
            } else if let Some(val) = trimmed.strip_prefix("version:") {
                let clean = val.trim().trim_matches('"').trim_matches('\'');
                if !clean.is_empty() {
                    version = Some(clean.to_owned());
                }
            }
        }
    }
    if description.is_none() && !desc_lines.is_empty() {
        description = Some(desc_lines.join(" "));
    }
    ParsedSkillFrontmatter {
        name: name.unwrap_or_else(|| fallback_name.to_owned()),
        description: description.unwrap_or_default(),
        version,
    }
}

/// Returns the target skills root for a QioQio-owned scope.
pub fn skill_root_for_scope(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
) -> CapabilityResult<PathBuf> {
    match scope {
        CapabilityScope::Global => Ok(qioqio_home.join("skills")),
        CapabilityScope::Project => {
            let ws = workspace_root.ok_or_else(|| {
                CapabilityError::Validation(
                    "project scope requires an active workspace directory".into(),
                )
            })?;
            Ok(ws.join(".qioqio").join("skills"))
        }
    }
}

pub(crate) fn canonical_workspace_key(workspace_root: &Path) -> String {
    fs::canonicalize(workspace_root)
        .unwrap_or_else(|_| workspace_root.to_path_buf())
        .display()
        .to_string()
}

/// Loads `$QIOQIO_HOME/skill-state.json` (returning empty defaults when absent).
#[must_use]
pub fn load_skill_state(qioqio_home: &Path) -> SkillStateDoc {
    let path = qioqio_home.join(SKILL_STATE_FILE);
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<SkillStateDoc>(&raw).ok())
        .unwrap_or(SkillStateDoc {
            version: 1,
            ..Default::default()
        })
}

fn save_skill_state(qioqio_home: &Path, doc: &SkillStateDoc) -> CapabilityResult<()> {
    let mut out = doc.clone();
    out.version = 1;
    let bytes = serde_json::to_vec_pretty(&out)?;
    write_private_atomic(&qioqio_home.join(SKILL_STATE_FILE), &bytes)
}

/// Returns the effective set of disabled skill names for a given workspace context.
#[must_use]
pub fn disabled_skill_names_for_context(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
) -> BTreeSet<String> {
    let doc = load_skill_state(qioqio_home);
    let mut out = doc.global_disabled;
    if let Some(ws) = workspace_root {
        let key = canonical_workspace_key(ws);
        if let Some(proj) = doc.project_disabled.get(&key) {
            out.extend(proj.iter().cloned());
        }
    }
    out
}

/// Enables or disables a skill by name/slug for the specified scope.
pub fn set_skill_enabled(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    skill_name: &str,
    enabled: bool,
) -> CapabilityResult<()> {
    let trimmed = skill_name.trim();
    if trimmed.is_empty() {
        return Err(CapabilityError::Validation(
            "skill name cannot be empty".into(),
        ));
    }
    let mut doc = load_skill_state(qioqio_home);
    match scope {
        CapabilityScope::Global => {
            if enabled {
                doc.global_disabled.remove(trimmed);
            } else {
                doc.global_disabled.insert(trimmed.to_owned());
            }
        }
        CapabilityScope::Project => {
            let ws = workspace_root.ok_or_else(|| {
                CapabilityError::Validation(
                    "project scope requires an active workspace directory".into(),
                )
            })?;
            let key = canonical_workspace_key(ws);
            let set = doc.project_disabled.entry(key).or_default();
            if enabled {
                set.remove(trimmed);
            } else {
                set.insert(trimmed.to_owned());
            }
        }
    }
    save_skill_state(qioqio_home, &doc)
}

/// Discovers all Skills across Project, Global, and External read-only roots with precedence
/// (`Project > Global > External`) and shadowing annotations.
#[must_use]
pub fn discover_all_skills(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
) -> Vec<SkillEntry> {
    discover_all_skills_with_home(qioqio_home, workspace_root, resolve_user_home().as_deref())
}

/// Testable variant allowing explicit OS home directory injection.
#[must_use]
pub fn discover_all_skills_with_home(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    user_home: Option<&Path>,
) -> Vec<SkillEntry> {
    struct ScanRoot {
        dir: PathBuf,
        scope: Option<CapabilityScope>,
        source_kind: CapabilitySourceKind,
        source_label: &'static str,
        read_only: bool,
    }

    let mut roots: Vec<ScanRoot> = Vec::new();
    if let Some(ws) = workspace_root {
        roots.push(ScanRoot {
            dir: ws.join(".qioqio").join("skills"),
            scope: Some(CapabilityScope::Project),
            source_kind: CapabilitySourceKind::QioQioProject,
            source_label: "project",
            read_only: false,
        });
        roots.push(ScanRoot {
            dir: ws.join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::WorkspaceOther,
            source_label: "workspace/skills",
            read_only: true,
        });
        roots.push(ScanRoot {
            dir: ws.join(".agents").join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::WorkspaceOther,
            source_label: "workspace/.agents",
            read_only: true,
        });
        roots.push(ScanRoot {
            dir: ws.join(".codebuddy").join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::WorkspaceOther,
            source_label: "workspace/.codebuddy",
            read_only: true,
        });
    }

    // QioQio Global owned skills (`$QIOQIO_HOME/skills`)
    roots.push(ScanRoot {
        dir: qioqio_home.join("skills"),
        scope: Some(CapabilityScope::Global),
        source_kind: CapabilitySourceKind::QioQioGlobal,
        source_label: "global",
        read_only: false,
    });

    // External read-only Agent skill directories (never mutated)
    if let Some(home) = user_home {
        // Also scan qioqiod's default macOS/AppSupport skills directory as external if distinct
        let app_support_skills = home
            .join("Library")
            .join("Application Support")
            .join("QioQio")
            .join("skills");
        if app_support_skills != qioqio_home.join("skills") && app_support_skills.is_dir() {
            roots.push(ScanRoot {
                dir: app_support_skills,
                scope: None,
                source_kind: CapabilitySourceKind::ExternalReadOnly,
                source_label: "qioqiod",
                read_only: true,
            });
        }
        roots.push(ScanRoot {
            dir: home.join(".claude").join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::ExternalReadOnly,
            source_label: "claude-code",
            read_only: true,
        });
        roots.push(ScanRoot {
            dir: home.join(".codex").join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::ExternalReadOnly,
            source_label: "codex",
            read_only: true,
        });
        roots.push(ScanRoot {
            dir: home.join(".agents").join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::ExternalReadOnly,
            source_label: "agents-user",
            read_only: true,
        });
        roots.push(ScanRoot {
            dir: home.join(".codebuddy").join("skills"),
            scope: None,
            source_kind: CapabilitySourceKind::ExternalReadOnly,
            source_label: "codebuddy-user",
            read_only: true,
        });
    }

    let state = load_skill_state(qioqio_home);
    let proj_disabled: BTreeSet<String> = workspace_root
        .map(canonical_workspace_key)
        .and_then(|k| state.project_disabled.get(&k).cloned())
        .unwrap_or_default();

    let mut seen_canon_paths = BTreeSet::new();
    let mut winners: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::new();

    for root in roots {
        let Ok(entries) = fs::read_dir(&root.dir) else {
            continue;
        };
        let mut child_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        child_dirs.sort();

        for dir in child_dirs {
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let canon = fs::canonicalize(&skill_md).unwrap_or_else(|_| skill_md.clone());
            if !seen_canon_paths.insert(canon) {
                continue;
            }
            let slug = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let raw = fs::read_to_string(&skill_md).unwrap_or_default();
            let fm = parse_skill_frontmatter(&raw, &slug);
            let content_hash = sha256_hex(raw.as_bytes());
            let upstream = fs::read_to_string(dir.join(SKILL_SOURCE_SIDECAR_FILE))
                .ok()
                .and_then(|s| serde_json::from_str::<SkillSourceSidecar>(&s).ok());
            let (has_references, has_scripts, extra_files) = inspect_skill_companion_files(&dir);

            let norm = fm.name.to_ascii_lowercase();
            let is_disabled = state.global_disabled.contains(&fm.name)
                || state.global_disabled.contains(&slug)
                || proj_disabled.contains(&fm.name)
                || proj_disabled.contains(&slug);

            let shadowed_by = if let Some(winner) = winners.get(&norm) {
                Some(winner.clone())
            } else {
                winners.insert(norm, root.source_label.to_owned());
                None
            };

            let key = format!("{}:{}:{}", root.source_label, slug, skill_md.display());
            out.push(SkillEntry {
                key,
                slug,
                name: fm.name,
                description: fm.description,
                version: fm.version,
                scope: root.scope,
                source_kind: root.source_kind.clone(),
                source_label: root.source_label.to_owned(),
                read_only: root.read_only,
                enabled: !is_disabled,
                path: skill_md,
                dir,
                content_hash,
                has_references,
                has_scripts,
                extra_files,
                upstream,
                shadowed_by,
            });
        }
    }

    out
}

pub(crate) fn inspect_skill_companion_files(dir: &Path) -> (bool, bool, Vec<String>) {
    let mut has_references = false;
    let mut has_scripts = false;
    let mut extra = Vec::new();
    collect_rel_files(dir, dir, &mut extra, 0);
    extra.sort();
    for rel in &extra {
        if rel.starts_with("references/") {
            has_references = true;
        }
        if rel.starts_with("scripts/") {
            has_scripts = true;
        }
    }
    (has_references, has_scripts, extra)
}

fn collect_rel_files(root: &Path, cur: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 4 || out.len() >= 128 {
        return;
    }
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || name == SKILL_SOURCE_SIDECAR_FILE || name == "SKILL.md" {
            continue;
        }
        if p.is_dir() {
            collect_rel_files(root, &p, out, depth + 1);
        } else if p.is_file()
            && let Ok(rel) = p.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Reads the full markdown contents of a skill's `SKILL.md`.
pub fn read_skill_markdown(skill_md_path: &Path) -> CapabilityResult<String> {
    if !skill_md_path.is_file() {
        return Err(CapabilityError::NotFound(format!(
            "SKILL.md not found at '{}'",
            skill_md_path.display()
        )));
    }
    Ok(fs::read_to_string(skill_md_path)?)
}

/// Creates a blank or user-authored QioQio-owned Skill in Global or Project scope.
#[allow(clippy::too_many_arguments)]
pub fn create_blank_skill(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    raw_slug: &str,
    name: Option<&str>,
    description: &str,
    body: Option<&str>,
    conflict: ConflictPolicy,
) -> CapabilityResult<SkillEntry> {
    let base_slug = sanitize_slug(raw_slug)?;
    let root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    fs::create_dir_all(&root)?;

    let final_slug = resolve_target_slug(&root, &base_slug, conflict)?;
    let skill_dir = root.join(&final_slug);
    fs::create_dir_all(&skill_dir)?;
    let canon_dir = ensure_contained_under(&root, &skill_dir)?;

    let display_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&final_slug)
        .replace(['\r', '\n'], " ");
    let safe_desc = description.trim().replace(['\r', '\n'], " ");
    let body_text = body
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "# {display_name}\n\n## When to use\nDescribe when this skill should be activated.\n\n## Instructions\n1. Step one\n2. Step two\n"
            )
        });
    let markdown = format!(
        "---\nname: {display_name}\ndescription: \"{}\"\nversion: 1.0.0\n---\n\n{body_text}\n",
        safe_desc.replace('"', "\\\"")
    );
    let skill_md = canon_dir.join("SKILL.md");
    write_atomic(&skill_md, markdown.as_bytes())?;

    let sidecar = SkillSourceSidecar {
        kind: "manual".into(),
        installed_hash: sha256_hex(markdown.as_bytes()),
        installed_version: Some("1.0.0".into()),
        updated_at: now_unix_ms(),
        ..Default::default()
    };
    write_atomic(
        &canon_dir.join(SKILL_SOURCE_SIDECAR_FILE),
        &serde_json::to_vec_pretty(&sidecar)?,
    )?;

    discover_all_skills(qioqio_home, workspace_root)
        .into_iter()
        .find(|s| s.scope == Some(scope) && s.slug == final_slug)
        .ok_or_else(|| CapabilityError::NotFound(format!("created skill '{final_slug}' missing")))
}

/// Updates the `SKILL.md` body of a QioQio-owned Skill (refuses read-only/external paths).
pub fn update_owned_skill(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    raw_slug: &str,
    markdown: &str,
) -> CapabilityResult<PathBuf> {
    let slug = sanitize_slug(raw_slug)?;
    let root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    let target_dir = root.join(&slug);
    if !target_dir.is_dir() {
        return Err(CapabilityError::NotFound(format!(
            "owned skill '{slug}' not found in {} scope",
            scope.as_str()
        )));
    }
    let canon_dir = ensure_contained_under(&root, &target_dir)?;
    let skill_md = canon_dir.join("SKILL.md");
    write_atomic(&skill_md, markdown.as_bytes())?;

    // Update sidecar hash if sidecar exists
    let sidecar_path = canon_dir.join(SKILL_SOURCE_SIDECAR_FILE);
    if let Ok(raw) = fs::read_to_string(&sidecar_path)
        && let Ok(mut sidecar) = serde_json::from_str::<SkillSourceSidecar>(&raw)
    {
        sidecar.installed_hash = sha256_hex(markdown.as_bytes());
        sidecar.updated_at = now_unix_ms();
        let _ = write_atomic(&sidecar_path, &serde_json::to_vec_pretty(&sidecar)?);
    }
    Ok(skill_md)
}

/// Permanently deletes a QioQio-owned Skill directory (strictly refuses external paths).
pub fn delete_owned_skill(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    raw_slug: &str,
) -> CapabilityResult<()> {
    let slug = sanitize_slug(raw_slug)?;
    let root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    let target_dir = root.join(&slug);
    if !target_dir.exists() {
        return Err(CapabilityError::NotFound(format!(
            "owned skill '{slug}' not found in {} scope",
            scope.as_str()
        )));
    }
    let canon_dir = ensure_contained_under(&root, &target_dir)?;
    fs::remove_dir_all(&canon_dir)?;
    Ok(())
}

/// Copies a read-only external (or workspace) Skill folder into a QioQio-owned scope without
/// modifying the source directory.
pub fn copy_external_skill_to_qioqio(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    source_dir: &Path,
    target_scope: CapabilityScope,
    conflict: ConflictPolicy,
) -> CapabilityResult<SkillEntry> {
    let source_md = source_dir.join("SKILL.md");
    if !source_md.is_file() {
        return Err(CapabilityError::Validation(format!(
            "source directory '{}' does not contain SKILL.md",
            source_dir.display()
        )));
    }
    let fallback_slug = source_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "copied-skill".into());
    let raw_md = fs::read_to_string(&source_md)?;
    let fm = parse_skill_frontmatter(&raw_md, &fallback_slug);
    let base_slug = sanitize_slug(&fm.name).unwrap_or_else(|_| {
        sanitize_slug(&fallback_slug).unwrap_or_else(|_| "copied-skill".into())
    });

    let root = skill_root_for_scope(qioqio_home, workspace_root, target_scope)?;
    fs::create_dir_all(&root)?;
    let final_slug = resolve_target_slug(&root, &base_slug, conflict)?;
    let dest_dir = root.join(&final_slug);
    if dest_dir.exists() {
        let canon = ensure_contained_under(&root, &dest_dir)?;
        fs::remove_dir_all(canon)?;
    }
    copy_skill_dir_recursive(source_dir, &dest_dir, 0)?;

    let sidecar = SkillSourceSidecar {
        kind: "external_copy".into(),
        url: Some(source_dir.display().to_string()),
        installed_hash: sha256_hex(raw_md.as_bytes()),
        installed_version: fm.version,
        updated_at: now_unix_ms(),
        ..Default::default()
    };
    write_atomic(
        &dest_dir.join(SKILL_SOURCE_SIDECAR_FILE),
        &serde_json::to_vec_pretty(&sidecar)?,
    )?;

    discover_all_skills(qioqio_home, workspace_root)
        .into_iter()
        .find(|s| s.scope == Some(target_scope) && s.slug == final_slug)
        .ok_or_else(|| CapabilityError::NotFound(format!("copied skill '{final_slug}' missing")))
}

pub(crate) fn resolve_target_slug(
    root: &Path,
    base_slug: &str,
    conflict: ConflictPolicy,
) -> CapabilityResult<String> {
    let exists = root.join(base_slug).exists();
    if !exists {
        return Ok(base_slug.to_owned());
    }
    match conflict {
        ConflictPolicy::Skip => Err(CapabilityError::Conflict(format!(
            "skill '{base_slug}' already exists"
        ))),
        ConflictPolicy::Overwrite => Ok(base_slug.to_owned()),
        ConflictPolicy::Rename => Ok(unique_slug_with(base_slug, |cand| root.join(cand).exists())),
    }
}

pub(crate) fn copy_skill_dir_recursive(src: &Path, dst: &Path, depth: usize) -> CapabilityResult<()> {
    if depth > 6 {
        return Err(CapabilityError::Security(
            "skill directory nesting exceeds safety depth limit (6)".into(),
        ));
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".DS_Store" || name_str == SKILL_SOURCE_SIDECAR_FILE {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            // Skip symlinks to prevent escaping source/destination roots.
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if file_type.is_dir() {
            copy_skill_dir_recursive(&from, &to, depth + 1)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
