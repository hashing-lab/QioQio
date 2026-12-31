//! Session-touched external file discovery & grouping for the right-dock File Tree.
//!
//! When a thread works in `"No Project"` mode (its isolated `~/.qioqio/workspaces/<tid>/` scratch
//! folder is empty) or touches files outside its workspace, `<session_dir>/files_touched.json`
//! records the real files written/read during the session. This module filters out internal
//! harness artifacts (`.spills/`, session logs), groups paths cleanly under existing local
//! projects or compacted ancestor roots, and suggests a matching project for one-click binding.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::domain::{NO_PROJECT_ID, Project};
use crate::infra::git::resolve_existing_dir;

/// A compacted directory group of external files touched during a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionFileGroup {
    /// Stable key used to track expand/collapse state in `file_tree_expanded_dirs`.
    pub dir_key: String,
    /// Human-readable root label (project name, `~/...`, or `/tmp`).
    pub label: String,
    /// Whether this group should start expanded on first load (`false` for `/tmp` scratch output).
    pub default_expanded: bool,
    /// Sorted `(relative_path_within_group, absolute_path_on_disk)` entries.
    pub files: Vec<(String, String)>,
}

fn should_skip_touched_segment(seg: &str) -> bool {
    matches!(
        seg,
        ".git" | "target" | "node_modules" | ".next" | "dist" | "__pycache__" | ".spills"
    )
}

fn is_internal_session_artifact(path: &Path, canon_session_dir: Option<&Path>) -> bool {
    if let Some(sdir) = canon_session_dir
        && path.starts_with(sdir)
    {
        return true;
    }
    let raw = path.to_string_lossy();
    raw.contains("/.spills/")
        || raw.contains("\\.spills\\")
        || raw.contains("/.qioqio/desktop/sessions/")
        || raw.contains("\\.qioqio\\desktop\\sessions\\")
}

/// Loads real, existing external files from `<session_dir>/files_touched.json`, excluding internal
/// harness spill/session artifacts and paths already covered by `workdir`.
#[must_use]
pub(crate) fn load_session_touched_files(
    session_dir: &Path,
    workdir: Option<&Path>,
) -> Vec<String> {
    let manifest_path = session_dir.join("files_touched.json");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_str::<Vec<String>>(&raw) else {
        return Vec::new();
    };
    let canon_session_dir = session_dir.canonicalize().ok();
    let canon_workdir = workdir.and_then(|w| w.canonicalize().ok());
    let mut out = Vec::new();
    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
            continue;
        }
        if p.components()
            .filter_map(|c| match c {
                Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .any(should_skip_touched_segment)
        {
            continue;
        }
        let Ok(canon) = p.canonicalize() else {
            continue;
        };
        if !canon.is_file() {
            continue;
        }
        if is_internal_session_artifact(&canon, canon_session_dir.as_deref()) {
            continue;
        }
        if let Some(ref wd) = canon_workdir
            && canon.starts_with(wd)
        {
            continue;
        }
        out.push(canon.to_string_lossy().into_owned());
    }
    out.sort();
    out.dedup();
    out
}

fn shorten_home_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Ok(home) = std::env::var("HOME") {
        let home_trim = home.trim_end_matches('/');
        if !home_trim.is_empty() {
            if raw == home_trim {
                return "~".to_owned();
            }
            if let Some(rest) = raw.strip_prefix(&format!("{home_trim}/")) {
                return format!("~/{rest}");
            }
        }
    }
    raw.into_owned()
}

fn common_parent_dir(paths: &[PathBuf]) -> PathBuf {
    let Some(first_parent) = paths.first().and_then(|p| p.parent()) else {
        return PathBuf::from("/");
    };
    let mut common: Vec<Component<'_>> = first_parent.components().collect();
    for p in paths.iter().skip(1) {
        let Some(parent) = p.parent() else {
            return PathBuf::from("/");
        };
        let comps: Vec<Component<'_>> = parent.components().collect();
        let shared = common
            .iter()
            .zip(comps.iter())
            .take_while(|(a, b)| a == b)
            .count();
        common.truncate(shared);
    }
    if common.is_empty() {
        PathBuf::from("/")
    } else {
        common.into_iter().collect()
    }
}

fn local_project_roots(projects: &[Project]) -> Vec<(&Project, PathBuf)> {
    let mut roots: Vec<(&Project, PathBuf)> = projects
        .iter()
        .filter(|p| p.id != NO_PROJECT_ID && !p.is_remote() && !p.root_path.trim().is_empty())
        .filter_map(|p| {
            let dir = resolve_existing_dir(&p.root_path)?;
            let canon = dir.canonicalize().unwrap_or(dir);
            Some((p, canon))
        })
        .collect();
    // Prefer the most specific (deepest) project root when projects are nested.
    roots.sort_by_key(|a| std::cmp::Reverse(a.1.as_os_str().len()));
    roots
}

/// Suggests an existing local project that contains the most files from `touched_paths`.
#[must_use]
pub(crate) fn suggest_project_for_session_files<'a>(
    touched_paths: &[String],
    projects: &'a [Project],
) -> Option<&'a Project> {
    if touched_paths.is_empty() {
        return None;
    }
    let roots = local_project_roots(projects);
    if roots.is_empty() {
        return None;
    }
    let mut counts: Vec<(&'a Project, usize)> = Vec::new();
    for raw in touched_paths {
        let p = Path::new(raw);
        if let Some((proj, _)) = roots.iter().find(|(_, root)| p.starts_with(root)) {
            if let Some((_, cnt)) = counts.iter_mut().find(|(existing, _)| existing.id == proj.id) {
                *cnt += 1;
            } else {
                counts.push((proj, 1));
            }
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
    counts.first().map(|(proj, _)| *proj)
}

/// Groups absolute `touched_paths` cleanly into compacted root folders:
/// 1. Matched local projects (sorted by file count desc, expanded by default)
/// 2. Other non-temp directories (compacted to common parent, expanded by default)
/// 3. Temporary directories (`/tmp`, `/var/tmp`, collapsed by default so scratch logs stay quiet)
#[must_use]
pub(crate) fn group_session_touched_files(
    touched_paths: &[String],
    projects: &[Project],
) -> Vec<SessionFileGroup> {
    if touched_paths.is_empty() {
        return Vec::new();
    }
    let roots = local_project_roots(projects);
    let mut project_buckets: BTreeMap<String, (String, PathBuf, Vec<PathBuf>)> = BTreeMap::new();
    let mut temp_files: Vec<PathBuf> = Vec::new();
    let mut other_files: Vec<PathBuf> = Vec::new();

    for raw in touched_paths {
        let path = PathBuf::from(raw);
        if let Some((proj, root)) = roots.iter().find(|(_, root)| path.starts_with(root)) {
            project_buckets
                .entry(proj.id.clone())
                .or_insert_with(|| (proj.name.clone(), root.clone(), Vec::new()))
                .2
                .push(path);
        } else if path.starts_with("/tmp") || path.starts_with("/var/tmp") {
            temp_files.push(path);
        } else {
            other_files.push(path);
        }
    }

    let make_group =
        |dir_key: String, label: String, root: &Path, files: Vec<PathBuf>, default_expanded: bool| {
            let mut pairs: Vec<(String, String)> = files
                .into_iter()
                .map(|abs| {
                    let rel = abs
                        .strip_prefix(root)
                        .ok()
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            abs.file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or_default()
                                .to_owned()
                        });
                    (rel, abs.to_string_lossy().into_owned())
                })
                .collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            SessionFileGroup {
                dir_key,
                label,
                default_expanded,
                files: pairs,
            }
        };

    let mut groups: Vec<(u8, usize, SessionFileGroup)> = Vec::new();

    for (pid, (pname, root, files)) in project_buckets {
        let count = files.len();
        groups.push((
            0,
            count,
            make_group(format!("session-root::proj::{pid}"), pname, &root, files, true),
        ));
    }

    if !other_files.is_empty() {
        let common = common_parent_dir(&other_files);
        let label = shorten_home_prefix(&common);
        let count = other_files.len();
        groups.push((
            1,
            count,
            make_group(
                format!("session-root::dir::{}", common.to_string_lossy()),
                label,
                &common,
                other_files,
                true,
            ),
        ));
    }

    if !temp_files.is_empty() {
        let common = common_parent_dir(&temp_files);
        let label = common.to_string_lossy().into_owned();
        let count = temp_files.len();
        groups.push((
            2,
            count,
            make_group(
                format!("session-root::tmp::{}", common.to_string_lossy()),
                label,
                &common,
                temp_files,
                false,
            ),
        ));
    }

    groups.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.label.cmp(&b.2.label))
    });
    groups.into_iter().map(|(_, _, g)| g).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_external_touched_files_and_filters_spills_and_workdir() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("session");
        let spills_dir = session_dir.join(".spills");
        let workdir = tmp.path().join("scratch");
        let ext_dir = tmp.path().join("cve-reproduce").join("autopwn");
        std::fs::create_dir_all(&spills_dir).unwrap();
        std::fs::create_dir_all(&workdir).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();

        let spill = spills_dir.join("0001_bash.txt");
        let in_ws = workdir.join("local.txt");
        let ext_a = ext_dir.join("autopwn.py");
        let ext_b = ext_dir.join("README.md");
        std::fs::write(&spill, "spill").unwrap();
        std::fs::write(&in_ws, "local").unwrap();
        std::fs::write(&ext_a, "print(1)").unwrap();
        std::fs::write(&ext_b, "# readme").unwrap();

        let manifest = vec![
            spill.to_string_lossy().into_owned(),
            in_ws.to_string_lossy().into_owned(),
            ext_a.to_string_lossy().into_owned(),
            ext_b.to_string_lossy().into_owned(),
            tmp.path().join("missing.py").to_string_lossy().into_owned(),
        ];
        std::fs::write(
            session_dir.join("files_touched.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();

        let loaded = load_session_touched_files(&session_dir, Some(&workdir));
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().any(|p| p.ends_with("autopwn.py")));
        assert!(loaded.iter().any(|p| p.ends_with("README.md")));
    }

    #[test]
    fn groups_and_suggests_matching_local_project_while_collapsing_tmp() {
        let tmp = tempfile::tempdir().unwrap();
        let proj_dir = tmp.path().join("cve-reproduce");
        std::fs::create_dir_all(proj_dir.join("autopwn")).unwrap();
        let f1 = proj_dir.join("autopwn").join("autopwn.py");
        let f2 = proj_dir.join("autopwn").join("README.md");
        std::fs::write(&f1, "x").unwrap();
        std::fs::write(&f2, "y").unwrap();

        let projects = vec![
            Project::no_project_sentinel(),
            Project {
                id: "proj-cve".into(),
                name: "cve-reproduce".into(),
                root_path: proj_dir.to_string_lossy().into_owned(),
                default_branch: "main".into(),
                git_remote: String::new(),
                collapsed: false,
                module_overrides: Default::default(),
                module_option_overrides: Default::default(),
                remote_host_id: None,
            },
        ];
        let paths = vec![
            f1.canonicalize().unwrap().to_string_lossy().into_owned(),
            f2.canonicalize().unwrap().to_string_lossy().into_owned(),
            "/tmp/probe.log".to_owned(),
        ];

        let suggested = suggest_project_for_session_files(&paths, &projects)
            .expect("must suggest matching cve-reproduce project");
        assert_eq!(suggested.id, "proj-cve");

        let groups = group_session_touched_files(&paths, &projects);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].label, "cve-reproduce");
        assert!(groups[0].default_expanded);
        assert_eq!(groups[0].files.len(), 2);
        assert_eq!(groups[0].files[0].0, "autopwn/README.md");
        assert_eq!(groups[1].label, "/tmp");
        assert!(!groups[1].default_expanded);
    }
}
