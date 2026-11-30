//! File-system helpers shared by the audit verifiers: isolated work-tree snapshots,
//! template diffing and scoped temporary directories.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{EvalError, EvalResult};

/// Directories that only hold build or harness bookkeeping and never belong in a snapshot
/// unless explicitly requested (reusing the compiler cache speeds up repeated builds).
pub const BUILD_ARTIFACTS: &[&str] = &["out", "cache"];
const HARNESS_ARTIFACTS: &[&str] = &[".qioqio", ".git", "node_modules"];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// A temporary directory that is removed when dropped.
pub struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    pub fn new(tag: &str) -> EvalResult<Self> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "qioqio_audit_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Creates an empty sub-directory and returns its path.
    pub fn subdir(&self, name: &str) -> EvalResult<PathBuf> {
        let path = self.root.join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// What a snapshot keeps besides sources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyOptions {
    /// Keep `out/` and `cache/` so forge can reuse compiled artifacts.
    pub keep_build_artifacts: bool,
}

fn is_excluded(rel: &str, skip: &[&str], opts: CopyOptions) -> bool {
    if HARNESS_ARTIFACTS.contains(&rel) {
        return true;
    }
    if !opts.keep_build_artifacts && BUILD_ARTIFACTS.contains(&rel) {
        return true;
    }
    skip.iter()
        .any(|s| rel == *s || rel.starts_with(&format!("{s}/")))
}

/// Copies one directory entry (`src`) into the directory `dst`, skipping excluded paths.
fn copy_entry(src: &Path, dst: &Path, opts: CopyOptions, skip: &[&str]) -> EvalResult<()> {
    let name = src.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    copy_inner(src, dst, "", name, opts, skip)
}

#[allow(clippy::too_many_arguments)]
fn copy_inner(
    src: &Path,
    dst: &Path,
    rel_prefix: &str,
    name: &str,
    opts: CopyOptions,
    skip: &[&str],
) -> EvalResult<()> {
    let rel = if rel_prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{rel_prefix}/{name}")
    };
    if is_excluded(&rel, skip, opts) {
        return Ok(());
    }
    let target = dst.join(name);
    if src.is_dir() {
        std::fs::create_dir_all(&target)?;
        for entry in sorted_entries(src)? {
            let child = entry
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            copy_inner(&entry, &target, &rel, child, opts, skip)?;
        }
    } else if src.is_file() {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, &target)?;
    }
    Ok(())
}

/// Directory entries sorted by path, so traversals are deterministic.
pub fn sorted_entries(dir: &Path) -> EvalResult<Vec<PathBuf>> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    entries.sort();
    Ok(entries)
}

/// Copies the *contents* of `src` into the existing directory `dst`.
pub fn copy_contents(src: &Path, dst: &Path, opts: CopyOptions, skip: &[&str]) -> EvalResult<()> {
    if !src.is_dir() {
        return Err(EvalError::Execution(format!(
            "workspace template '{}' does not exist",
            src.display()
        )));
    }
    for entry in sorted_entries(src)? {
        copy_entry(&entry, dst, opts, skip)?;
    }
    Ok(())
}

/// Lists every file under `root/subdir` as `subdir/relative/path`, sorted.
pub fn list_files(root: &Path, subdir: &str) -> Vec<PathBuf> {
    let base = root.join(subdir);
    let mut out = Vec::new();
    collect_files(&base, root, &mut out);
    out.sort();
    out
}

fn collect_files(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if HARNESS_ARTIFACTS.contains(&name) || BUILD_ARTIFACTS.contains(&name) {
                continue;
            }
            collect_files(&path, root, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
}

/// Kind of difference between the pristine template and the agent's work tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiffKind {
    Added,
    Modified,
    Removed,
}

/// Byte-compares every file under `subdir` in `template` and `current`.
pub fn diff_trees(template: &Path, current: &Path, subdir: &str) -> Vec<(String, DiffKind)> {
    let mut out = Vec::new();
    let before = list_files(template, subdir);
    let after = list_files(current, subdir);
    for rel in &after {
        let path = rel.to_string_lossy().replace('\\', "/");
        let kind = match std::fs::read(template.join(rel)) {
            Ok(old) => match std::fs::read(current.join(rel)) {
                Ok(new) if old == new => continue,
                Ok(_) => DiffKind::Modified,
                Err(_) => DiffKind::Modified,
            },
            Err(_) => DiffKind::Added,
        };
        out.push((path, kind));
    }
    for rel in &before {
        if !after.contains(rel) {
            out.push((rel.to_string_lossy().replace('\\', "/"), DiffKind::Removed));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_workspace_is_removed_on_drop() {
        let path = {
            let ws = TempWorkspace::new("unit").unwrap();
            ws.subdir("a/b").unwrap();
            ws.path().to_path_buf()
        };
        assert!(!path.exists());
    }

    #[test]
    fn copy_contents_honours_skip_list_and_build_artefacts() {
        let src = TempWorkspace::new("src").unwrap();
        let dst = TempWorkspace::new("dst").unwrap();
        std::fs::write(src.path().join("foundry.toml"), "x").unwrap();
        std::fs::create_dir_all(src.path().join("src")).unwrap();
        std::fs::write(src.path().join("src/a.sol"), "a").unwrap();
        std::fs::create_dir_all(src.path().join("test/poc")).unwrap();
        std::fs::write(src.path().join("test/poc/p.t.sol"), "p").unwrap();
        std::fs::create_dir_all(src.path().join("test/regression")).unwrap();
        std::fs::write(src.path().join("test/regression/r.t.sol"), "r").unwrap();
        std::fs::create_dir_all(src.path().join("out")).unwrap();
        std::fs::write(src.path().join("out/x.json"), "{}").unwrap();
        std::fs::create_dir_all(src.path().join(".qioqio")).unwrap();
        std::fs::write(src.path().join(".qioqio/y"), "y").unwrap();

        let target = dst.subdir("work").unwrap();
        copy_contents(src.path(), &target, CopyOptions::default(), &["test/poc"]).unwrap();

        assert!(target.join("foundry.toml").is_file());
        assert!(target.join("src/a.sol").is_file());
        assert!(target.join("test/regression/r.t.sol").is_file());
        assert!(!target.join("test/poc").exists());
        assert!(!target.join("out").exists());
        assert!(!target.join(".qioqio").exists());

        copy_contents(
            src.path(),
            &target,
            CopyOptions {
                keep_build_artifacts: true,
            },
            &[],
        )
        .unwrap();
        assert!(target.join("out/x.json").is_file());
        assert!(!target.join(".qioqio").exists());
    }

    #[test]
    fn diff_trees_reports_added_modified_and_removed() {
        let template = TempWorkspace::new("tpl").unwrap();
        let current = TempWorkspace::new("cur").unwrap();
        for root in [template.path(), current.path()] {
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(root.join("src/same.sol"), "same").unwrap();
            std::fs::write(root.join("src/changed.sol"), "v1").unwrap();
        }
        std::fs::write(template.path().join("src/gone.sol"), "gone").unwrap();
        std::fs::write(current.path().join("src/changed.sol"), "v2").unwrap();
        std::fs::write(current.path().join("src/new.sol"), "new").unwrap();
        std::fs::create_dir_all(current.path().join("out")).unwrap();
        std::fs::write(current.path().join("out/ignore.sol"), "build artefact").unwrap();

        let mut diff = diff_trees(template.path(), current.path(), "src");
        diff.sort();
        assert_eq!(
            diff,
            vec![
                ("src/changed.sol".to_owned(), DiffKind::Modified),
                ("src/gone.sol".to_owned(), DiffKind::Removed),
                ("src/new.sol".to_owned(), DiffKind::Added),
            ]
        );
    }
}
