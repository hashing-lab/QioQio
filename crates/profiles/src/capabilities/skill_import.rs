//! Preview and installation of Skills from local folders/files, `.zip` archives,
//! and GitHub / Git / HTTPS URLs, plus upstream update checking and syncing.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use super::skills::{
    SKILL_SOURCE_SIDECAR_FILE, SkillCandidate, SkillEntry, SkillSourceSidecar,
    copy_skill_dir_recursive, inspect_skill_companion_files, parse_skill_frontmatter,
    resolve_target_slug, skill_root_for_scope,
};
use super::{
    CapabilityError, CapabilityResult, CapabilityScope, ConflictPolicy, ensure_contained_under,
    now_unix_ms, sanitize_slug, sha256_hex, write_atomic,
};

const MAX_ZIP_FILES: usize = 512;
const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 20 * 1024 * 1024;
const MAX_REMOTE_MARKDOWN_BYTES: usize = 1024 * 1024;
const MAX_REMOTE_ARCHIVE_BYTES: usize = 25 * 1024 * 1024;

/// Per-item outcome during a Skill import operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillImportOutcome {
    pub slug: String,
    pub name: String,
    pub rel_path: String,
    /// `"installed"` | `"skipped"` | `"error"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Summary report returned after importing one or more Skills.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillImportReport {
    pub scope: String,
    pub installed: Vec<SkillImportOutcome>,
    pub skipped: Vec<SkillImportOutcome>,
    pub errors: Vec<SkillImportOutcome>,
}

/// Parsed form of a remote Skill URL (GitHub repo/tree/blob, raw HTTPS `SKILL.md`, or generic Git).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ParsedRemoteSkillUrl {
    GitHubRepo {
        owner: String,
        repo: String,
        branch: Option<String>,
        subpath: Option<String>,
        original_url: String,
    },
    DirectMarkdown {
        raw_url: String,
        repo: Option<String>,
        branch: Option<String>,
        skill_path: Option<String>,
        fallback_slug: String,
        original_url: String,
    },
    GenericGit {
        git_url: String,
        branch: Option<String>,
        subpath: Option<String>,
    },
}

/// Fetched remote payload cached between preview and install so we never download twice.
#[derive(Debug, Clone)]
pub struct RemoteSkillPreview {
    pub parsed: ParsedRemoteSkillUrl,
    pub resolved_branch: Option<String>,
    pub candidates: Vec<SkillCandidate>,
    payload: RemotePayload,
}

#[derive(Debug, Clone)]
enum RemotePayload {
    ZipBytes {
        bytes: Vec<u8>,
    },
    SingleMarkdown {
        markdown: String,
        slug: String,
    },
    ClonedTempDir {
        temp_dir: PathBuf,
        subpath: Option<String>,
    },
}

/// Result of checking upstream for updates on a single Skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum SkillUpdateStatus {
    UpToDate {
        checked_at: u64,
    },
    UpdateAvailable {
        checked_at: u64,
        remote_hash: String,
        remote_version: Option<String>,
        remote_markdown: String,
    },
    Untracked,
    Error {
        message: String,
    },
}

fn is_allowed_http_url(parsed: &Url) -> bool {
    match parsed.scheme() {
        "https" => true,
        "http" => matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "::1")
        ),
        _ => false,
    }
}

/// Parses a GitHub shorthand (`owner/repo`), GitHub repo/tree/blob URL, raw HTTPS `SKILL.md` URL,
/// or generic HTTPS `.git` repository URL.
pub fn parse_remote_skill_url(raw: &str) -> CapabilityResult<ParsedRemoteSkillUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CapabilityError::Validation("URL cannot be empty".into()));
    }

    // Support concise `owner/repo` or `owner/repo/path/to/skill` shorthand when no scheme present.
    if !trimmed.contains("://") && !trimmed.starts_with('/') && !trimmed.starts_with('.') {
        let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2
            && !parts[0].contains('.')
            && parts[0]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            let owner = parts[0].to_owned();
            let repo = parts[1].trim_end_matches(".git").to_owned();
            let subpath = (parts.len() > 2).then(|| parts[2..].join("/"));
            return Ok(ParsedRemoteSkillUrl::GitHubRepo {
                original_url: format!("https://github.com/{owner}/{repo}"),
                owner,
                repo,
                branch: None,
                subpath,
            });
        }
    }

    let url = Url::parse(trimmed)
        .map_err(|e| CapabilityError::Validation(format!("invalid URL '{trimmed}': {e}")))?;
    if !is_allowed_http_url(&url) {
        return Err(CapabilityError::Security(format!(
            "only https:// URLs (or loopback http:// for local tests) are allowed, got '{}'",
            url.scheme()
        )));
    }

    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let segments: Vec<&str> = url
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    if host == "github.com" && segments.len() >= 2 {
        let owner = segments[0].to_owned();
        let repo = segments[1].trim_end_matches(".git").to_owned();
        if segments.len() >= 4 && segments[2] == "blob" {
            let branch = segments[3].to_owned();
            let rest = segments[4..].join("/");
            if rest.to_ascii_lowercase().ends_with(".md") {
                let raw_url = format!(
                    "https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{rest}"
                );
                let skill_path = Path::new(&rest)
                    .parent()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .filter(|s| !s.is_empty());
                let fallback_slug = skill_path
                    .as_deref()
                    .and_then(|p| p.rsplit('/').next())
                    .unwrap_or(&repo)
                    .to_owned();
                return Ok(ParsedRemoteSkillUrl::DirectMarkdown {
                    raw_url,
                    repo: Some(format!("{owner}/{repo}")),
                    branch: Some(branch),
                    skill_path,
                    fallback_slug,
                    original_url: trimmed.to_owned(),
                });
            }
        }
        if segments.len() >= 4 && segments[2] == "tree" {
            let branch = Some(segments[3].to_owned());
            let subpath = (segments.len() > 4).then(|| segments[4..].join("/"));
            return Ok(ParsedRemoteSkillUrl::GitHubRepo {
                owner,
                repo,
                branch,
                subpath,
                original_url: trimmed.to_owned(),
            });
        }
        return Ok(ParsedRemoteSkillUrl::GitHubRepo {
            owner,
            repo,
            branch: None,
            subpath: None,
            original_url: trimmed.to_owned(),
        });
    }

    if host == "raw.githubusercontent.com" && segments.len() >= 4 {
        let owner = segments[0];
        let repo = segments[1];
        let branch = segments[2];
        let rest = segments[3..].join("/");
        let skill_path = Path::new(&rest)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty());
        let fallback_slug = skill_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .unwrap_or(repo)
            .to_owned();
        return Ok(ParsedRemoteSkillUrl::DirectMarkdown {
            raw_url: trimmed.to_owned(),
            repo: Some(format!("{owner}/{repo}")),
            branch: Some(branch.to_owned()),
            skill_path,
            fallback_slug,
            original_url: trimmed.to_owned(),
        });
    }

    if trimmed.to_ascii_lowercase().ends_with(".md") {
        let fallback_slug = segments
            .iter()
            .rev()
            .find(|s| !s.eq_ignore_ascii_case("SKILL.md"))
            .map(|s| s.trim_end_matches(".md").to_owned())
            .unwrap_or_else(|| "imported-skill".into());
        return Ok(ParsedRemoteSkillUrl::DirectMarkdown {
            raw_url: trimmed.to_owned(),
            repo: None,
            branch: None,
            skill_path: None,
            fallback_slug,
            original_url: trimmed.to_owned(),
        });
    }

    Ok(ParsedRemoteSkillUrl::GenericGit {
        git_url: trimmed.to_owned(),
        branch: None,
        subpath: None,
    })
}

fn preview_excerpt(markdown: &str) -> String {
    markdown
        .lines()
        .take(24)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(1200)
        .collect()
}

/// Scans a local folder (single skill or multi-skill directory) or a single `.md` file
/// and returns candidate Skills for user preview & selection.
pub fn preview_local_skill_source(
    source_path: &Path,
    target_root: Option<&Path>,
) -> CapabilityResult<Vec<SkillCandidate>> {
    if !source_path.exists() {
        return Err(CapabilityError::NotFound(format!(
            "local path '{}' does not exist",
            source_path.display()
        )));
    }
    if source_path.is_file() {
        let ext = source_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext != "md" {
            return Err(CapabilityError::Validation(format!(
                "expected a SKILL.md / .md file or directory, got '{}'",
                source_path.display()
            )));
        }
        let raw = fs::read_to_string(source_path)?;
        let fallback = if source_path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
        {
            source_path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "skill".into())
        } else {
            source_path
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "skill".into())
        };
        let fm = parse_skill_frontmatter(&raw, &fallback);
        let slug = sanitize_slug(&fm.name)
            .or_else(|_| sanitize_slug(&fallback))
            .unwrap_or_else(|_| "skill".into());
        let already_exists = target_root.is_some_and(|r| r.join(&slug).exists());
        return Ok(vec![SkillCandidate {
            slug,
            name: fm.name,
            description: fm.description,
            version: fm.version,
            rel_path: ".".into(),
            markdown_preview: preview_excerpt(&raw),
            extra_files: Vec::new(),
            already_exists,
            source_hint: source_path.display().to_string(),
        }]);
    }

    let mut skill_dirs = Vec::new();
    find_skill_dirs_recursive(source_path, source_path, &mut skill_dirs, 0);
    skill_dirs.sort();
    if skill_dirs.is_empty() {
        return Err(CapabilityError::Validation(format!(
            "no SKILL.md found under '{}'",
            source_path.display()
        )));
    }

    let mut out = Vec::with_capacity(skill_dirs.len());
    for dir in skill_dirs {
        let rel = dir
            .strip_prefix(source_path)
            .ok()
            .map(|p| {
                let s = p.to_string_lossy().replace('\\', "/");
                if s.is_empty() { ".".to_owned() } else { s }
            })
            .unwrap_or_else(|| ".".into());
        let fallback = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "skill".into());
        let raw = fs::read_to_string(dir.join("SKILL.md")).unwrap_or_default();
        let fm = parse_skill_frontmatter(&raw, &fallback);
        let slug = sanitize_slug(&fm.name)
            .or_else(|_| sanitize_slug(&fallback))
            .unwrap_or_else(|_| "skill".into());
        let (_, _, extra_files) = inspect_skill_companion_files(&dir);
        let already_exists = target_root.is_some_and(|r| r.join(&slug).exists());
        out.push(SkillCandidate {
            slug,
            name: fm.name,
            description: fm.description,
            version: fm.version,
            rel_path: rel,
            markdown_preview: preview_excerpt(&raw),
            extra_files,
            already_exists,
            source_hint: dir.display().to_string(),
        });
    }
    Ok(out)
}

fn find_skill_dirs_recursive(root: &Path, cur: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 4 || out.len() >= 128 {
        return;
    }
    if cur.join("SKILL.md").is_file() {
        out.push(cur.to_path_buf());
        return;
    }
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            ".git" | "node_modules" | "target" | ".venv" | "__pycache__"
        ) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let _ = root;
        find_skill_dirs_recursive(root, &entry.path(), out, depth + 1);
    }
}

/// Imports selected (or all) Skills from a local directory or single `.md` file into target scope.
pub fn import_local_skills(
    source_path: &Path,
    selected_rel_paths: Option<&[String]>,
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    conflict: ConflictPolicy,
) -> CapabilityResult<SkillImportReport> {
    let target_root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    fs::create_dir_all(&target_root)?;
    let candidates = preview_local_skill_source(source_path, Some(&target_root))?;
    let filter: Option<BTreeSet<&str>> =
        selected_rel_paths.map(|list| list.iter().map(String::as_str).collect());

    let mut report = SkillImportReport {
        scope: scope.as_str().to_owned(),
        ..Default::default()
    };

    for cand in candidates {
        if let Some(ref set) = filter
            && !set.contains(cand.rel_path.as_str())
            && !set.contains(cand.slug.as_str())
            && !set.contains(cand.name.as_str())
        {
            continue;
        }
        let final_slug = match resolve_target_slug(&target_root, &cand.slug, conflict) {
            Ok(s) => s,
            Err(CapabilityError::Conflict(msg)) => {
                report.skipped.push(SkillImportOutcome {
                    slug: cand.slug,
                    name: cand.name,
                    rel_path: cand.rel_path,
                    status: "skipped".into(),
                    target_path: None,
                    message: Some(msg),
                });
                continue;
            }
            Err(err) => {
                report.errors.push(SkillImportOutcome {
                    slug: cand.slug,
                    name: cand.name,
                    rel_path: cand.rel_path,
                    status: "error".into(),
                    target_path: None,
                    message: Some(err.to_string()),
                });
                continue;
            }
        };

        let dest_dir = target_root.join(&final_slug);
        if dest_dir.exists() {
            let canon = ensure_contained_under(&target_root, &dest_dir)?;
            fs::remove_dir_all(canon)?;
        }

        let install_res = if source_path.is_file() {
            fs::create_dir_all(&dest_dir)?;
            let raw = fs::read_to_string(source_path)?;
            write_atomic(&dest_dir.join("SKILL.md"), raw.as_bytes())?;
            Ok(sha256_hex(raw.as_bytes()))
        } else {
            let src_dir = if cand.rel_path == "." {
                source_path.to_path_buf()
            } else {
                source_path.join(&cand.rel_path)
            };
            copy_skill_dir_recursive(&src_dir, &dest_dir, 0)?;
            let raw = fs::read_to_string(dest_dir.join("SKILL.md")).unwrap_or_default();
            Ok::<String, CapabilityError>(sha256_hex(raw.as_bytes()))
        };

        match install_res {
            Ok(hash) => {
                let sidecar = SkillSourceSidecar {
                    kind: "local_import".into(),
                    url: Some(source_path.display().to_string()),
                    skill_path: (cand.rel_path != ".").then(|| cand.rel_path.clone()),
                    installed_hash: hash,
                    installed_version: cand.version.clone(),
                    updated_at: now_unix_ms(),
                    ..Default::default()
                };
                let _ = write_atomic(
                    &dest_dir.join(SKILL_SOURCE_SIDECAR_FILE),
                    &serde_json::to_vec_pretty(&sidecar)?,
                );
                report.installed.push(SkillImportOutcome {
                    slug: final_slug,
                    name: cand.name,
                    rel_path: cand.rel_path,
                    status: "installed".into(),
                    target_path: Some(dest_dir.join("SKILL.md")),
                    message: None,
                });
            }
            Err(err) => {
                report.errors.push(SkillImportOutcome {
                    slug: final_slug,
                    name: cand.name,
                    rel_path: cand.rel_path,
                    status: "error".into(),
                    target_path: None,
                    message: Some(err.to_string()),
                });
            }
        }
    }

    Ok(report)
}

fn validate_safe_zip_rel_path(name: &str) -> CapabilityResult<PathBuf> {
    let trimmed = name.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(CapabilityError::Security(format!(
            "unsafe zip entry path '{name}'"
        )));
    }
    let path = PathBuf::from(trimmed);
    for comp in path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CapabilityError::Security(format!(
                    "zip-slip path rejected: '{name}'"
                )));
            }
        }
    }
    Ok(path)
}

struct ScannedZipSkill {
    rel_dir: String,
    candidate: SkillCandidate,
    files: Vec<(String, Vec<u8>)>,
}

fn scan_zip_bytes(
    bytes: &[u8],
    subpath_filter: Option<&str>,
    target_root: Option<&Path>,
    source_hint: &str,
) -> CapabilityResult<(String, Vec<ScannedZipSkill>)> {
    let cursor = Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| CapabilityError::Validation(format!("invalid .zip archive: {e}")))?;

    if archive.len() > MAX_ZIP_FILES {
        return Err(CapabilityError::Security(format!(
            "zip archive contains {} entries (limit {MAX_ZIP_FILES})",
            archive.len()
        )));
    }

    let mut raw_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| CapabilityError::Validation(format!("zip entry error: {e}")))?;
        let raw_name = entry
            .name()
            .map_err(|e| CapabilityError::Validation(format!("zip entry name error: {e}")))?
            .into_owned();
        if entry.is_dir() || raw_name.ends_with('/') {
            continue;
        }
        // Reject Unix symlinks (mode 0o120000).
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(CapabilityError::Security(format!(
                "zip archive contains symlink entry '{raw_name}'"
            )));
        }
        let safe_path = validate_safe_zip_rel_path(&raw_name)?;
        let rel_str = safe_path.to_string_lossy().replace('\\', "/");
        if rel_str.starts_with("__MACOSX/")
            || rel_str.contains("/.git/")
            || rel_str.starts_with(".git/")
            || rel_str.ends_with("/.DS_Store")
            || rel_str == ".DS_Store"
        {
            continue;
        }
        let declared_size = entry.size();
        total_bytes = total_bytes.saturating_add(declared_size);
        if total_bytes > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(CapabilityError::Security(format!(
                "zip uncompressed size exceeds {} MB limit",
                MAX_ZIP_UNCOMPRESSED_BYTES / (1024 * 1024)
            )));
        }
        let mut buf = Vec::with_capacity(declared_size.min(1024 * 1024) as usize);
        entry
            .by_ref()
            .take(MAX_ZIP_UNCOMPRESSED_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(CapabilityError::Security(
                "zip entry exceeds uncompressed size limit".into(),
            ));
        }
        raw_files.push((rel_str, buf));
    }

    // Detect common single root wrapper folder (e.g. `repo-main/...` from GitHub zipballs).
    let common_root = {
        let first_seg = raw_files
            .first()
            .and_then(|(p, _)| p.split('/').next())
            .filter(|s| !s.is_empty());
        if let Some(seg) = first_seg
            && raw_files
                .iter()
                .all(|(p, _)| p.starts_with(&format!("{seg}/")))
        {
            format!("{seg}/")
        } else {
            String::new()
        }
    };

    let normalized_files: Vec<(String, Vec<u8>)> = raw_files
        .into_iter()
        .map(|(p, data)| {
            let stripped = p.strip_prefix(&common_root).unwrap_or(&p).to_owned();
            (stripped, data)
        })
        .collect();

    let sub_prefix = subpath_filter
        .map(|s| s.trim().trim_matches('/').to_owned())
        .filter(|s| !s.is_empty());

    let mut skill_dirs: BTreeSet<String> = BTreeSet::new();
    for (rel, _) in &normalized_files {
        if rel == "SKILL.md" {
            if sub_prefix.is_none() {
                skill_dirs.insert(".".into());
            }
        } else if let Some(parent) = rel.strip_suffix("/SKILL.md") {
            let matches_sub = match &sub_prefix {
                None => true,
                Some(sub) => parent == sub || parent.starts_with(&format!("{sub}/")),
            };
            if matches_sub {
                skill_dirs.insert(parent.to_owned());
            }
        }
    }

    if skill_dirs.is_empty() {
        return Err(CapabilityError::Validation(format!(
            "no SKILL.md found in archive '{source_hint}'"
        )));
    }

    let mut scanned = Vec::new();
    for dir in skill_dirs {
        let md_rel = if dir == "." {
            "SKILL.md".to_owned()
        } else {
            format!("{dir}/SKILL.md")
        };
        let Some((_, md_bytes)) = normalized_files.iter().find(|(p, _)| p == &md_rel) else {
            continue;
        };
        let raw_md = String::from_utf8_lossy(md_bytes).into_owned();
        let fallback = if dir == "." {
            Path::new(source_hint)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "imported-skill".into())
        } else {
            dir.rsplit('/').next().unwrap_or("imported-skill").to_owned()
        };
        let fm = parse_skill_frontmatter(&raw_md, &fallback);
        let slug = sanitize_slug(&fm.name)
            .or_else(|_| sanitize_slug(&fallback))
            .unwrap_or_else(|_| "imported-skill".into());

        let dir_prefix = if dir == "." {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut files = Vec::new();
        let mut extra_files = Vec::new();
        for (p, data) in &normalized_files {
            if dir == "." {
                if !p.is_empty() {
                    if p != "SKILL.md" {
                        extra_files.push(p.clone());
                    }
                    files.push((p.clone(), data.clone()));
                }
            } else if let Some(inner) = p.strip_prefix(&dir_prefix)
                && !inner.is_empty()
            {
                if inner != "SKILL.md" {
                    extra_files.push(inner.to_owned());
                }
                files.push((inner.to_owned(), data.clone()));
            }
        }
        extra_files.sort();
        let already_exists = target_root.is_some_and(|r| r.join(&slug).exists());
        let candidate = SkillCandidate {
            slug,
            name: fm.name,
            description: fm.description,
            version: fm.version,
            rel_path: dir.clone(),
            markdown_preview: preview_excerpt(&raw_md),
            extra_files,
            already_exists,
            source_hint: source_hint.to_owned(),
        };
        scanned.push(ScannedZipSkill {
            rel_dir: dir,
            candidate,
            files,
        });
    }

    Ok((common_root, scanned))
}

/// Inspects a `.zip` archive and returns all discovered Skill candidates safely without writing to disk.
pub fn preview_zip_skill_source(
    zip_path: &Path,
    target_root: Option<&Path>,
) -> CapabilityResult<Vec<SkillCandidate>> {
    if !zip_path.is_file() {
        return Err(CapabilityError::NotFound(format!(
            "zip archive '{}' not found",
            zip_path.display()
        )));
    }
    let bytes = fs::read(zip_path)?;
    let (_, scanned) = scan_zip_bytes(&bytes, None, target_root, &zip_path.display().to_string())?;
    Ok(scanned.into_iter().map(|s| s.candidate).collect())
}

/// Safely extracts selected (or all) Skills from a `.zip` archive into target scope.
pub fn import_zip_skills(
    zip_path: &Path,
    selected_rel_paths: Option<&[String]>,
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    conflict: ConflictPolicy,
) -> CapabilityResult<SkillImportReport> {
    let target_root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    fs::create_dir_all(&target_root)?;
    let bytes = fs::read(zip_path)?;
    let (_, scanned) = scan_zip_bytes(
        &bytes,
        None,
        Some(&target_root),
        &zip_path.display().to_string(),
    )?;
    install_scanned_zip_skills(
        scanned,
        selected_rel_paths,
        &target_root,
        scope,
        conflict,
        |cand| SkillSourceSidecar {
            kind: "zip_import".into(),
            url: Some(zip_path.display().to_string()),
            skill_path: (cand.rel_path != ".").then(|| cand.rel_path.clone()),
            installed_hash: String::new(),
            installed_version: cand.version.clone(),
            updated_at: now_unix_ms(),
            ..Default::default()
        },
    )
}

fn install_scanned_zip_skills(
    scanned: Vec<ScannedZipSkill>,
    selected_rel_paths: Option<&[String]>,
    target_root: &Path,
    scope: CapabilityScope,
    conflict: ConflictPolicy,
    make_sidecar: impl Fn(&SkillCandidate) -> SkillSourceSidecar,
) -> CapabilityResult<SkillImportReport> {
    let filter: Option<BTreeSet<&str>> =
        selected_rel_paths.map(|list| list.iter().map(String::as_str).collect());
    let mut report = SkillImportReport {
        scope: scope.as_str().to_owned(),
        ..Default::default()
    };

    for item in scanned {
        let cand = item.candidate;
        if let Some(ref set) = filter
            && !set.contains(item.rel_dir.as_str())
            && !set.contains(cand.slug.as_str())
            && !set.contains(cand.name.as_str())
        {
            continue;
        }
        let final_slug = match resolve_target_slug(target_root, &cand.slug, conflict) {
            Ok(s) => s,
            Err(CapabilityError::Conflict(msg)) => {
                report.skipped.push(SkillImportOutcome {
                    slug: cand.slug,
                    name: cand.name,
                    rel_path: cand.rel_path,
                    status: "skipped".into(),
                    target_path: None,
                    message: Some(msg),
                });
                continue;
            }
            Err(err) => {
                report.errors.push(SkillImportOutcome {
                    slug: cand.slug,
                    name: cand.name,
                    rel_path: cand.rel_path,
                    status: "error".into(),
                    target_path: None,
                    message: Some(err.to_string()),
                });
                continue;
            }
        };

        let dest_dir = target_root.join(&final_slug);
        if dest_dir.exists() {
            let canon = ensure_contained_under(target_root, &dest_dir)?;
            fs::remove_dir_all(canon)?;
        }
        fs::create_dir_all(&dest_dir)?;
        let canon_dest = ensure_contained_under(target_root, &dest_dir)?;

        let mut skill_md_hash = String::new();
        for (rel, data) in item.files {
            let safe_rel = validate_safe_zip_rel_path(&rel)?;
            let target_file = canon_dest.join(&safe_rel);
            if let Some(parent) = target_file.parent() {
                fs::create_dir_all(parent)?;
                let parent_canon = fs::canonicalize(parent)?;
                if !parent_canon.starts_with(&canon_dest) {
                    return Err(CapabilityError::Security(format!(
                        "extracted file parent escapes skill root: '{rel}'"
                    )));
                }
            }
            if rel == "SKILL.md" {
                skill_md_hash = sha256_hex(&data);
            }
            write_atomic(&target_file, &data)?;
        }

        let mut sidecar = make_sidecar(&cand);
        sidecar.installed_hash = skill_md_hash;
        let _ = write_atomic(
            &canon_dest.join(SKILL_SOURCE_SIDECAR_FILE),
            &serde_json::to_vec_pretty(&sidecar)?,
        );
        report.installed.push(SkillImportOutcome {
            slug: final_slug,
            name: cand.name,
            rel_path: cand.rel_path,
            status: "installed".into(),
            target_path: Some(canon_dest.join("SKILL.md")),
            message: None,
        });
    }

    Ok(report)
}

fn build_http_client() -> CapabilityResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("qioqio-harness/capabilities")
        .build()
        .map_err(|e| CapabilityError::Remote(format!("failed building HTTP client: {e}")))
}

async fn download_bytes_limited(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> CapabilityResult<Vec<u8>> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| CapabilityError::Remote(format!("request failed for '{url}': {e}")))?;
    if !resp.status().is_success() {
        return Err(CapabilityError::Remote(format!(
            "HTTP {} fetching '{url}'",
            resp.status().as_u16()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| CapabilityError::Remote(format!("failed reading body from '{url}': {e}")))?;
    if bytes.len() > max_bytes {
        return Err(CapabilityError::Security(format!(
            "remote response from '{url}' exceeds {} byte limit",
            max_bytes
        )));
    }
    Ok(bytes.to_vec())
}

/// Downloads and previews candidate Skills from a GitHub repo, raw HTTPS `SKILL.md` URL, or Git URL.
pub async fn preview_remote_skill_source(
    raw_url: &str,
    target_root: Option<&Path>,
) -> CapabilityResult<RemoteSkillPreview> {
    let parsed = parse_remote_skill_url(raw_url)?;
    let client = build_http_client()?;

    match &parsed {
        ParsedRemoteSkillUrl::DirectMarkdown {
            raw_url,
            fallback_slug,
            ..
        } => {
            let bytes =
                download_bytes_limited(&client, raw_url, MAX_REMOTE_MARKDOWN_BYTES).await?;
            let markdown = String::from_utf8(bytes).map_err(|_| {
                CapabilityError::Validation(format!("'{raw_url}' is not valid UTF-8 text"))
            })?;
            let fm = parse_skill_frontmatter(&markdown, fallback_slug);
            let slug = sanitize_slug(&fm.name)
                .or_else(|_| sanitize_slug(fallback_slug))
                .unwrap_or_else(|_| "imported-skill".into());
            let already_exists = target_root.is_some_and(|r| r.join(&slug).exists());
            let cand = SkillCandidate {
                slug: slug.clone(),
                name: fm.name,
                description: fm.description,
                version: fm.version,
                rel_path: ".".into(),
                markdown_preview: preview_excerpt(&markdown),
                extra_files: Vec::new(),
                already_exists,
                source_hint: raw_url.clone(),
            };
            Ok(RemoteSkillPreview {
                parsed,
                resolved_branch: None,
                candidates: vec![cand],
                payload: RemotePayload::SingleMarkdown { markdown, slug },
            })
        }
        ParsedRemoteSkillUrl::GitHubRepo {
            owner,
            repo,
            branch,
            subpath,
            original_url,
        } => {
            let branches: Vec<String> = match branch {
                Some(b) => vec![b.clone()],
                None => vec!["main".into(), "master".into()],
            };
            let mut last_err = String::new();
            let mut fetched: Option<(String, Vec<u8>)> = None;
            for b in branches {
                let zip_url =
                    format!("https://codeload.github.com/{owner}/{repo}/zip/refs/heads/{b}");
                match download_bytes_limited(&client, &zip_url, MAX_REMOTE_ARCHIVE_BYTES).await {
                    Ok(bytes) => {
                        fetched = Some((b, bytes));
                        break;
                    }
                    Err(err) => {
                        last_err = err.to_string();
                    }
                }
            }
            let Some((resolved_branch, bytes)) = fetched else {
                return Err(CapabilityError::Remote(format!(
                    "failed downloading GitHub archive for '{owner}/{repo}': {last_err}"
                )));
            };
            let (_, scanned) =
                scan_zip_bytes(&bytes, subpath.as_deref(), target_root, original_url)?;
            let candidates = scanned.into_iter().map(|s| s.candidate).collect();
            Ok(RemoteSkillPreview {
                parsed,
                resolved_branch: Some(resolved_branch),
                candidates,
                payload: RemotePayload::ZipBytes { bytes },
            })
        }
        ParsedRemoteSkillUrl::GenericGit {
            git_url,
            branch,
            subpath,
        } => {
            let temp_dir = std::env::temp_dir().join(format!(
                "qioqio-skill-git-{}-{}",
                std::process::id(),
                now_unix_ms()
            ));
            let mut cmd = tokio::process::Command::new("git");
            cmd.arg("clone").arg("--depth").arg("1");
            if let Some(b) = branch {
                cmd.arg("--branch").arg(b);
            }
            cmd.arg(git_url).arg(&temp_dir);
            let output = cmd.output().await.map_err(|e| {
                CapabilityError::Remote(format!("failed launching git clone: {e}"))
            })?;
            if !output.status.success() {
                let _ = fs::remove_dir_all(&temp_dir);
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(CapabilityError::Remote(format!(
                    "git clone failed for '{git_url}': {}",
                    stderr.trim()
                )));
            }
            let scan_root = match subpath {
                Some(sub) => temp_dir.join(sub),
                None => temp_dir.clone(),
            };
            let candidates = match preview_local_skill_source(&scan_root, target_root) {
                Ok(c) => c,
                Err(err) => {
                    let _ = fs::remove_dir_all(&temp_dir);
                    return Err(err);
                }
            };
            let resolved_branch = branch.clone();
            let subpath_owned = subpath.clone();
            Ok(RemoteSkillPreview {
                parsed,
                resolved_branch,
                candidates,
                payload: RemotePayload::ClonedTempDir {
                    temp_dir,
                    subpath: subpath_owned,
                },
            })
        }
    }
}

/// Installs selected (or all) Skills from a previously fetched [`RemoteSkillPreview`].
pub fn install_remote_skills(
    preview: &RemoteSkillPreview,
    selected_rel_paths: Option<&[String]>,
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    conflict: ConflictPolicy,
) -> CapabilityResult<SkillImportReport> {
    let target_root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    fs::create_dir_all(&target_root)?;

    match &preview.payload {
        RemotePayload::SingleMarkdown { markdown, slug } => {
            let mut report = SkillImportReport {
                scope: scope.as_str().to_owned(),
                ..Default::default()
            };
            let Some(cand) = preview.candidates.first() else {
                return Ok(report);
            };
            if let Some(sel) = selected_rel_paths
                && !sel.iter().any(|s| s == "." || s == slug || s == &cand.name)
            {
                return Ok(report);
            }
            let final_slug = match resolve_target_slug(&target_root, slug, conflict) {
                Ok(s) => s,
                Err(CapabilityError::Conflict(msg)) => {
                    report.skipped.push(SkillImportOutcome {
                        slug: slug.clone(),
                        name: cand.name.clone(),
                        rel_path: ".".into(),
                        status: "skipped".into(),
                        target_path: None,
                        message: Some(msg),
                    });
                    return Ok(report);
                }
                Err(err) => return Err(err),
            };
            let dest_dir = target_root.join(&final_slug);
            fs::create_dir_all(&dest_dir)?;
            let canon = ensure_contained_under(&target_root, &dest_dir)?;
            let skill_md = canon.join("SKILL.md");
            write_atomic(&skill_md, markdown.as_bytes())?;

            let (repo, branch, skill_path, raw_url, orig_url) = match &preview.parsed {
                ParsedRemoteSkillUrl::DirectMarkdown {
                    raw_url,
                    repo,
                    branch,
                    skill_path,
                    original_url,
                    ..
                } => (
                    repo.clone(),
                    branch.clone(),
                    skill_path.clone(),
                    Some(raw_url.clone()),
                    Some(original_url.clone()),
                ),
                _ => (None, None, None, None, None),
            };
            let sidecar = SkillSourceSidecar {
                kind: "https_url".into(),
                repo,
                branch,
                skill_path,
                url: orig_url,
                raw_url,
                installed_hash: sha256_hex(markdown.as_bytes()),
                installed_version: cand.version.clone(),
                updated_at: now_unix_ms(),
            };
            write_atomic(
                &canon.join(SKILL_SOURCE_SIDECAR_FILE),
                &serde_json::to_vec_pretty(&sidecar)?,
            )?;
            report.installed.push(SkillImportOutcome {
                slug: final_slug,
                name: cand.name.clone(),
                rel_path: ".".into(),
                status: "installed".into(),
                target_path: Some(skill_md),
                message: None,
            });
            Ok(report)
        }
        RemotePayload::ZipBytes { bytes } => {
            let (owner_repo, branch, subpath, orig_url) = match &preview.parsed {
                ParsedRemoteSkillUrl::GitHubRepo {
                    owner,
                    repo,
                    subpath,
                    original_url,
                    ..
                } => (
                    format!("{owner}/{repo}"),
                    preview
                        .resolved_branch
                        .clone()
                        .unwrap_or_else(|| "main".into()),
                    subpath.as_deref(),
                    original_url.clone(),
                ),
                _ => (String::new(), "main".into(), None, String::new()),
            };
            let (_, scanned) = scan_zip_bytes(bytes, subpath, Some(&target_root), &orig_url)?;
            install_scanned_zip_skills(
                scanned,
                selected_rel_paths,
                &target_root,
                scope,
                conflict,
                |cand| {
                    let raw_rel = if cand.rel_path == "." {
                        "SKILL.md".to_owned()
                    } else {
                        format!("{}/SKILL.md", cand.rel_path)
                    };
                    let raw_url = format!(
                        "https://raw.githubusercontent.com/{owner_repo}/{branch}/{raw_rel}"
                    );
                    SkillSourceSidecar {
                        kind: "github_repo".into(),
                        repo: Some(owner_repo.clone()),
                        branch: Some(branch.clone()),
                        skill_path: (cand.rel_path != ".").then(|| cand.rel_path.clone()),
                        url: Some(orig_url.clone()),
                        raw_url: Some(raw_url),
                        installed_hash: String::new(),
                        installed_version: cand.version.clone(),
                        updated_at: now_unix_ms(),
                    }
                },
            )
        }
        RemotePayload::ClonedTempDir { temp_dir, subpath } => {
            let scan_root = match subpath {
                Some(sub) => temp_dir.join(sub),
                None => temp_dir.clone(),
            };
            let report = import_local_skills(
                &scan_root,
                selected_rel_paths,
                qioqio_home,
                workspace_root,
                scope,
                conflict,
            );
            let _ = fs::remove_dir_all(temp_dir);
            report
        }
    }
}

/// Checks whether a remote-installed QioQio Skill has a newer `SKILL.md` upstream.
pub async fn check_skill_update(entry: &SkillEntry) -> SkillUpdateStatus {
    let Some(upstream) = &entry.upstream else {
        return SkillUpdateStatus::Untracked;
    };
    let raw_url = if let Some(u) = upstream.raw_url.as_deref().filter(|s| !s.trim().is_empty()) {
        u.to_owned()
    } else if let Some(repo) = upstream.repo.as_deref().filter(|s| !s.trim().is_empty()) {
        let branch = upstream
            .branch
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("main");
        let path_part = match upstream.skill_path.as_deref() {
            Some(p) if !p.trim().is_empty() && p != "." => format!("{}/SKILL.md", p.trim_matches('/')),
            _ => "SKILL.md".to_owned(),
        };
        format!("https://raw.githubusercontent.com/{repo}/{branch}/{path_part}")
    } else {
        return SkillUpdateStatus::Untracked;
    };

    let Ok(parsed_url) = Url::parse(&raw_url) else {
        return SkillUpdateStatus::Error {
            message: format!("invalid upstream raw URL '{raw_url}'"),
        };
    };
    if !is_allowed_http_url(&parsed_url) {
        return SkillUpdateStatus::Error {
            message: format!("upstream URL scheme not allowed: '{}'", parsed_url.scheme()),
        };
    }
    let client = match build_http_client() {
        Ok(c) => c,
        Err(e) => {
            return SkillUpdateStatus::Error {
                message: e.to_string(),
            };
        }
    };
    let bytes = match download_bytes_limited(&client, &raw_url, MAX_REMOTE_MARKDOWN_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            return SkillUpdateStatus::Error {
                message: e.to_string(),
            };
        }
    };
    let Ok(remote_markdown) = String::from_utf8(bytes) else {
        return SkillUpdateStatus::Error {
            message: "upstream SKILL.md is not valid UTF-8".into(),
        };
    };
    let remote_hash = sha256_hex(remote_markdown.as_bytes());
    let checked_at = now_unix_ms();
    if remote_hash == entry.content_hash {
        SkillUpdateStatus::UpToDate { checked_at }
    } else {
        let fm = parse_skill_frontmatter(&remote_markdown, &entry.slug);
        SkillUpdateStatus::UpdateAvailable {
            checked_at,
            remote_hash,
            remote_version: fm.version,
            remote_markdown,
        }
    }
}

/// Applies a fetched upstream `SKILL.md` update to a QioQio-owned Skill directory.
pub fn apply_skill_update(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    entry: &SkillEntry,
    remote_markdown: &str,
    remote_hash: &str,
    remote_version: Option<&str>,
) -> CapabilityResult<PathBuf> {
    if entry.read_only {
        return Err(CapabilityError::ReadOnly(format!(
            "skill '{}' is read-only; copy it to QioQio first",
            entry.name
        )));
    }
    let scope = entry.scope.ok_or_else(|| {
        CapabilityError::ReadOnly(format!("skill '{}' is not QioQio-managed", entry.name))
    })?;
    let root = skill_root_for_scope(qioqio_home, workspace_root, scope)?;
    let canon_dir = ensure_contained_under(&root, &entry.dir)?;
    let skill_md = canon_dir.join("SKILL.md");
    write_atomic(&skill_md, remote_markdown.as_bytes())?;

    let sidecar_path = canon_dir.join(SKILL_SOURCE_SIDECAR_FILE);
    let mut sidecar = fs::read_to_string(&sidecar_path)
        .ok()
        .and_then(|s| serde_json::from_str::<SkillSourceSidecar>(&s).ok())
        .unwrap_or_default();
    sidecar.installed_hash = remote_hash.to_owned();
    if let Some(v) = remote_version {
        sidecar.installed_version = Some(v.to_owned());
    }
    sidecar.updated_at = now_unix_ms();
    write_atomic(&sidecar_path, &serde_json::to_vec_pretty(&sidecar)?)?;
    Ok(skill_md)
}
