//! Sandboxed host directory browsing and `.gitignore`-aware workspace search for Remote Hub.
//!
//! Security invariants:
//! - Never defaults to `$HOME` or `/`; `allowed_roots` must be explicitly configured or derived
//!   from local Desktop projects.
//! - Uses `std::fs::canonicalize` containment checks to prevent `..` traversal and symlink escapes.
//! - Physically hides and rejects sensitive directories/files (`.ssh`, `.aws`, `.gnupg`, `.env*`,
//!   private keys, credential stores, `.git`, etc.).

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use ignore::WalkBuilder;

use crate::error::{DaemonError, DaemonResult};

use super::bridge::{
    HostDirListing, RemoteBrowseDirEntry, RemoteSearchKind, RemoteWorkspaceEntry,
    RemoteWorkspaceEntryKind,
};

const MAX_WALK_VISITED: usize = 4_000;

/// Resolves canonical, deduplicated, existing local directories from explicit `allowed_browse_roots`
/// and local project roots. Never falls back to `$HOME` or `/`.
#[must_use]
pub fn resolve_allowed_roots(
    configured_roots: &[String],
    project_roots: &[String],
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in configured_roots.iter().chain(project_roots.iter()) {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("ssh://")
            || trimmed.starts_with("remote://")
            || trimmed == "__no_project__"
        {
            continue;
        }
        let path = Path::new(trimmed);
        if let Ok(canon) = std::fs::canonicalize(path)
            && canon.is_dir()
            && !has_sensitive_component(&canon)
            && seen.insert(canon.clone())
        {
            out.push(canon);
        }
    }
    out
}

/// Returns `true` if `name` matches a sensitive directory or secret/key file pattern that must be
/// hidden from remote listings and rejected by path validation.
#[must_use]
pub fn is_sensitive_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if matches!(
        lower.as_str(),
        ".ssh"
            | ".aws"
            | ".gnupg"
            | ".gpg"
            | ".kube"
            | ".docker"
            | ".npmrc"
            | ".netrc"
            | ".git"
            | ".env"
            | "credentials.json"
            | "credentials.toml"
            | "htpasswd"
            | ".pypirc"
    ) {
        return true;
    }
    if lower.starts_with(".env.")
        || lower.starts_with("secrets.")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_ecdsa")
    {
        return true;
    }
    [".pem", ".key", ".p12", ".pfx", ".kdbx", ".ovpn"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn has_sensitive_component(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(s) => s.to_str().is_some_and(is_sensitive_name),
        _ => false,
    })
}

fn canonicalize_allowed_roots(allowed_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in allowed_roots {
        if let Ok(canon) = std::fs::canonicalize(root)
            && canon.is_dir()
            && seen.insert(canon.clone())
        {
            out.push(canon);
        }
    }
    out
}

/// Validates that `requested` resolves (via `canonicalize`) inside at least one root in
/// `allowed_roots`, points to a directory, and contains no sensitive path components.
pub fn validate_contained_path(
    requested: &Path,
    allowed_roots: &[PathBuf],
) -> DaemonResult<PathBuf> {
    let canon_roots = canonicalize_allowed_roots(allowed_roots);
    if canon_roots.is_empty() {
        return Err(DaemonError::Unauthorized(
            "no allowed browse roots configured on host".to_owned(),
        ));
    }
    if requested.as_os_str().is_empty() {
        return Err(DaemonError::InvalidTarget(
            "requested path must not be empty".to_owned(),
        ));
    }
    if has_sensitive_component(requested) {
        return Err(DaemonError::Unauthorized(
            "access to sensitive directory or file is denied".to_owned(),
        ));
    }

    let canon_target = std::fs::canonicalize(requested).map_err(|_| {
        DaemonError::Unauthorized("target path does not exist or cannot be resolved".to_owned())
    })?;

    let Some(matched_root) = canon_roots.iter().find(|r| canon_target.starts_with(r)) else {
        return Err(DaemonError::Unauthorized(
            "path is outside allowed browse roots".to_owned(),
        ));
    };

    if let Ok(rel) = canon_target.strip_prefix(matched_root)
        && has_sensitive_component(rel)
    {
        return Err(DaemonError::Unauthorized(
            "access to sensitive directory or file is denied".to_owned(),
        ));
    }

    if !canon_target.is_dir() {
        return Err(DaemonError::InvalidTarget(
            "requested path is not a directory".to_owned(),
        ));
    }

    Ok(canon_target)
}

/// Lists directories inside the sandboxed `allowed_roots`.
pub fn browse_host_dir(
    path: Option<&str>,
    allowed_roots: &[PathBuf],
) -> DaemonResult<HostDirListing> {
    let canon_roots = canonicalize_allowed_roots(allowed_roots);
    if canon_roots.is_empty() {
        return Err(DaemonError::Unauthorized(
            "no allowed browse roots configured on host".to_owned(),
        ));
    }

    let trimmed = path.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        if canon_roots.len() == 1 {
            return list_canonical_dir(&canon_roots[0], &canon_roots);
        }
        let mut entries: Vec<RemoteBrowseDirEntry> = canon_roots
            .iter()
            .map(|root| {
                let path_str = root.to_string_lossy().into_owned();
                let name = root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| path_str.clone(), ToOwned::to_owned);
                RemoteBrowseDirEntry {
                    name,
                    path: path_str,
                    is_dir: true,
                    is_git_repo: root.join(".git").exists(),
                }
            })
            .collect();
        entries.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.path.cmp(&b.path))
        });
        return Ok(HostDirListing {
            current_path: String::new(),
            parent_path: None,
            entries,
        });
    }

    let canon_dir = validate_contained_path(Path::new(trimmed), &canon_roots)?;
    list_canonical_dir(&canon_dir, &canon_roots)
}

fn list_canonical_dir(
    canon_dir: &Path,
    canon_roots: &[PathBuf],
) -> DaemonResult<HostDirListing> {
    let parent_path = canon_dir
        .parent()
        .filter(|parent| validate_contained_path(parent, canon_roots).is_ok())
        .map(|p| p.to_string_lossy().into_owned());

    let read_dir = std::fs::read_dir(canon_dir)?;
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if is_sensitive_name(&name) {
            continue;
        }
        let Ok(canon_entry) = std::fs::canonicalize(item.path()) else {
            continue;
        };
        if !canon_entry.is_dir() {
            continue;
        }
        let Some(matched_root) = canon_roots.iter().find(|r| canon_entry.starts_with(r)) else {
            continue;
        };
        if let Ok(rel) = canon_entry.strip_prefix(matched_root)
            && has_sensitive_component(rel)
        {
            continue;
        }
        entries.push(RemoteBrowseDirEntry {
            name,
            path: canon_entry.to_string_lossy().into_owned(),
            is_dir: true,
            is_git_repo: canon_entry.join(".git").exists(),
        });
    }

    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(HostDirListing {
        current_path: canon_dir.to_string_lossy().into_owned(),
        parent_path,
        entries,
    })
}

/// Searches workspace files (respecting `.gitignore` and sensitive-file filters) and local
/// `SKILL.md` manifests for remote `@file` / `@skill` autocomplete.
pub fn search_workspace_entries(
    workspace_root: &Path,
    query: &str,
    kind: RemoteSearchKind,
    limit: usize,
    qioqio_home: Option<&Path>,
) -> DaemonResult<Vec<RemoteWorkspaceEntry>> {
    let clamped_limit = limit.clamp(1, 200);
    let q_lower = query.trim().to_ascii_lowercase();
    let mut results = Vec::new();

    if matches!(kind, RemoteSearchKind::Skill | RemoteSearchKind::All) {
        let mut skills = collect_skills(workspace_root, &q_lower, qioqio_home);
        if matches!(kind, RemoteSearchKind::Skill) {
            skills.truncate(clamped_limit);
            return Ok(skills);
        }
        let skill_take = clamped_limit.min(skills.len());
        results.extend(skills.into_iter().take(skill_take));
    }

    if matches!(kind, RemoteSearchKind::File | RemoteSearchKind::All) && results.len() < clamped_limit {
        let remaining = clamped_limit - results.len();
        let files = collect_workspace_files(workspace_root, &q_lower, remaining)?;
        results.extend(files);
    }

    results.truncate(clamped_limit);
    Ok(results)
}

fn collect_workspace_files(
    workspace_root: &Path,
    q_lower: &str,
    limit: usize,
) -> DaemonResult<Vec<RemoteWorkspaceEntry>> {
    let canon_root = std::fs::canonicalize(workspace_root).map_err(|_| {
        DaemonError::InvalidTarget("workspace root does not exist".to_owned())
    })?;
    if !canon_root.is_dir() {
        return Err(DaemonError::InvalidTarget(
            "workspace root is not a directory".to_owned(),
        ));
    }

    let mut builder = WalkBuilder::new(&canon_root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .follow_links(false)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !(entry.depth() > 0
                && (name == "target" || name == "node_modules" || is_sensitive_name(&name)))
        });

    let mut candidates: Vec<(u8, RemoteWorkspaceEntry)> = Vec::new();
    for (visited, entry_res) in builder.build().enumerate() {
        if visited >= MAX_WALK_VISITED {
            break;
        }
        let Ok(entry) = entry_res else { continue };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon_root) else {
            continue;
        };
        if has_sensitive_component(rel) {
            continue;
        }
        let rel_posix = to_posix_rel(rel);
        if rel_posix.is_empty() {
            continue;
        }
        let Some(rank) = match_rank(&rel_posix.to_ascii_lowercase(), q_lower) else {
            continue;
        };
        let description = rel
            .parent()
            .map(to_posix_rel)
            .unwrap_or_default();
        let source = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_owned();
        candidates.push((
            rank,
            RemoteWorkspaceEntry {
                kind: RemoteWorkspaceEntryKind::File,
                name: rel_posix,
                description,
                source,
            },
        ));
    }

    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.name.len().cmp(&b.1.name.len()))
            .then_with(|| a.1.name.cmp(&b.1.name))
    });
    candidates.truncate(limit);
    Ok(candidates.into_iter().map(|(_, entry)| entry).collect())
}

fn to_posix_rel(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn match_rank(haystack_lower: &str, needle_lower: &str) -> Option<u8> {
    if needle_lower.is_empty() {
        return Some(0);
    }
    let file_name = haystack_lower.rsplit('/').next().unwrap_or(haystack_lower);
    if file_name.starts_with(needle_lower) {
        return Some(0);
    }
    if haystack_lower.contains(needle_lower) {
        return Some(1);
    }
    if is_subsequence(haystack_lower, needle_lower) {
        return Some(2);
    }
    None
}

fn is_subsequence(haystack: &str, needle: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut target) = chars.next() else {
        return true;
    };
    for ch in haystack.chars() {
        if ch == target {
            if let Some(next) = chars.next() {
                target = next;
            } else {
                return true;
            }
        }
    }
    false
}

fn collect_skills(
    workspace_root: &Path,
    q_lower: &str,
    qioqio_home: Option<&Path>,
) -> Vec<RemoteWorkspaceEntry> {
    let mut roots: Vec<(PathBuf, &'static str)> = vec![
        (workspace_root.join("skills"), "workspace"),
        (workspace_root.join(".qioqio").join("skills"), ".qioqio"),
    ];
    if let Some(home) = qioqio_home.map(Path::to_path_buf).or_else(resolve_qioqio_home) {
        roots.push((home.join("skills"), "user"));
    }

    let mut seen_names = HashSet::new();
    let mut entries = Vec::new();
    for (dir, source_tag) in roots {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            let sub = item.path();
            if !sub.is_dir() {
                continue;
            }
            let skill_md = sub.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let fallback_name = item.file_name().to_string_lossy().into_owned();
            let Ok(raw) = std::fs::read_to_string(&skill_md) else {
                continue;
            };
            let (name, description) = parse_skill_frontmatter(&raw, &fallback_name);
            let matches_query = q_lower.is_empty()
                || name.to_ascii_lowercase().contains(q_lower)
                || description.to_ascii_lowercase().contains(q_lower);
            if matches_query && seen_names.insert(name.clone()) {
                entries.push(RemoteWorkspaceEntry {
                    kind: RemoteWorkspaceEntryKind::Skill,
                    name,
                    description,
                    source: source_tag.to_owned(),
                });
            }
        }
    }

    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

fn resolve_qioqio_home() -> Option<PathBuf> {
    if let Some(val) = std::env::var_os("QIOQIO_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(val));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".qioqio"))
}

fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String) {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut lines = raw.lines();
    if lines.next().map(str::trim) == Some("---") {
        for line in lines {
            let trimmed = line.trim();
            if trimmed == "---" {
                break;
            }
            if let Some(val) = trimmed.strip_prefix("name:") {
                let cleaned = unquote_yaml_scalar(val);
                if !cleaned.is_empty() {
                    name = Some(cleaned);
                }
            } else if let Some(val) = trimmed.strip_prefix("description:") {
                let cleaned = unquote_yaml_scalar(val);
                if !cleaned.is_empty() {
                    description = Some(cleaned);
                }
            }
        }
    }
    (
        name.unwrap_or_else(|| fallback_name.to_owned()),
        description.unwrap_or_default(),
    )
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        return t[1..t.len() - 1].to_owned();
    }
    t.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_names_and_empty_roots_fail_closed() {
        assert!(is_sensitive_name(".ssh"));
        assert!(is_sensitive_name(".AWS"));
        assert!(is_sensitive_name(".env"));
        assert!(is_sensitive_name(".env.production"));
        assert!(is_sensitive_name("credentials.json"));
        assert!(is_sensitive_name("credentials.toml"));
        assert!(is_sensitive_name("id_ed25519"));
        assert!(is_sensitive_name("server.pem"));
        assert!(is_sensitive_name("private.key"));
        assert!(!is_sensitive_name("src"));

        assert!(browse_host_dir(None, &[]).is_err());
        assert!(resolve_allowed_roots(&[], &[]).is_empty());
    }

    #[test]
    fn browse_blocks_traversal_symlink_escape_and_hides_sensitive_entries() {
        let outer = tempfile::tempdir().unwrap();
        let allowed = outer.path().join("allowed");
        let outside = outer.path().join("outside");
        std::fs::create_dir_all(allowed.join("repo/.git")).unwrap();
        std::fs::create_dir_all(allowed.join(".ssh")).unwrap();
        std::fs::write(allowed.join(".env.local"), "SECRET=1").unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, allowed.join("escape_link")).unwrap();

        let roots = vec![allowed.clone()];
        let listing = browse_host_dir(None, &roots).unwrap();
        assert_eq!(listing.parent_path, None);
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "repo");
        assert!(listing.entries[0].is_git_repo);

        // Traversal outside root or into .ssh is rejected.
        assert!(validate_contained_path(&allowed.join("../outside"), &roots).is_err());
        assert!(validate_contained_path(&allowed.join(".ssh"), &roots).is_err());
        #[cfg(unix)]
        assert!(validate_contained_path(&allowed.join("escape_link"), &roots).is_err());
    }

    #[test]
    fn search_workspace_respects_gitignore_and_finds_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::create_dir_all(root.join("ignored_dir")).unwrap();
        std::fs::write(root.join("ignored_dir/secret.rs"), "").unwrap();
        std::fs::write(root.join(".env"), "KEY=1").unwrap();
        std::fs::create_dir_all(root.join("skills/audit")).unwrap();
        std::fs::write(
            root.join("skills/audit/SKILL.md"),
            "---\nname: smart-audit\ndescription: \"Audit contracts\"\n---\n",
        )
        .unwrap();

        let files = search_workspace_entries(root, "main", RemoteSearchKind::File, 40, None).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "src/main.rs");

        let ignored = search_workspace_entries(root, "secret", RemoteSearchKind::File, 40, None).unwrap();
        assert!(ignored.is_empty());

        let env_res = search_workspace_entries(root, ".env", RemoteSearchKind::File, 40, None).unwrap();
        assert!(env_res.is_empty());

        let skills = search_workspace_entries(root, "audit", RemoteSearchKind::Skill, 40, None).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "smart-audit");
        assert_eq!(skills[0].description, "Audit contracts");
        assert_eq!(skills[0].source, "workspace");
    }
}
