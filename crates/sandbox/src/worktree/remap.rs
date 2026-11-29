use super::*;

pub(crate) fn remap_denied_paths_for_worktree(
    workspace_root: &Path,
    work_dir: &Path,
    denied_paths: &[PathBuf],
) -> CoreResult<Vec<PathBuf>> {
    let norm_ws = canonicalize_with_nonexistent_tail(workspace_root)?;
    let lex_ws = normalize_lexical(workspace_root);
    let norm_wd = canonicalize_with_nonexistent_tail(work_dir)?;
    let mut out = Vec::with_capacity(denied_paths.len() * 2);

    for denied in denied_paths {
        if denied.is_absolute() {
            let norm_denied = canonicalize_with_nonexistent_tail(denied)?;
            out.push(norm_denied.clone());
            if let Ok(rel) = norm_denied.strip_prefix(&norm_ws) {
                out.push(norm_wd.join(rel));
            } else {
                let lex_denied = normalize_lexical(denied);
                if let Ok(rel) = lex_denied.strip_prefix(&lex_ws) {
                    out.push(norm_wd.join(rel));
                }
            }
        } else {
            out.push(denied.clone());
            let ws_joined = canonicalize_with_nonexistent_tail(&norm_ws.join(denied))?;
            if let Ok(rel) = ws_joined.strip_prefix(&norm_ws) {
                out.push(norm_wd.join(rel));
            }
        }
    }

    Ok(out)
}

pub(crate) fn remap_writable_paths_for_worktree(
    workspace_root: &Path,
    repo_root: &Path,
    writable_paths: &[PathBuf],
) -> CoreResult<Vec<RemappedWritablePath>> {
    let norm_ws = canonicalize_with_nonexistent_tail(workspace_root)?;
    let lex_ws = normalize_lexical(workspace_root);
    let norm_repo = canonicalize_with_nonexistent_tail(repo_root)?;
    let lex_repo = normalize_lexical(repo_root);
    let mut mapped = Vec::with_capacity(writable_paths.len());

    for wp in writable_paths {
        if wp.as_os_str().is_empty() || wp.to_string_lossy().contains('\0') {
            return Err(CoreError::SafetyViolation(
                "writable_path must be non-empty and must not contain NUL bytes".to_owned(),
            ));
        }

        let item = if wp.is_absolute() {
            let norm_wp = canonicalize_with_nonexistent_tail(wp)?;
            if let Ok(r) = norm_wp.strip_prefix(&norm_repo) {
                RemappedWritablePath::WorktreeRel(r.to_path_buf())
            } else if let Ok(r) = norm_wp.strip_prefix(&norm_ws) {
                RemappedWritablePath::WorktreeRel(r.to_path_buf())
            } else {
                let lex_wp = normalize_lexical(wp);
                if let Ok(r) = lex_wp.strip_prefix(&lex_repo) {
                    RemappedWritablePath::WorktreeRel(r.to_path_buf())
                } else if let Ok(r) = lex_wp.strip_prefix(&lex_ws) {
                    RemappedWritablePath::WorktreeRel(r.to_path_buf())
                } else {
                    RemappedWritablePath::ExternalAbs(norm_wp)
                }
            }
        } else {
            let lex_joined = normalize_lexical(&norm_ws.join(wp));
            if !lex_joined.starts_with(&norm_ws) && !lex_joined.starts_with(&norm_repo) {
                return Err(CoreError::SafetyViolation(format!(
                    "writable_path '{}' escapes workspace root '{}'",
                    wp.display(),
                    norm_ws.display()
                )));
            }
            let norm_joined = canonicalize_with_nonexistent_tail(&norm_ws.join(wp))?;
            if !norm_joined.starts_with(&norm_repo) {
                return Err(CoreError::SafetyViolation(format!(
                    "writable_path '{}' resolves to '{}' outside git worktree repo '{}'",
                    wp.display(),
                    norm_joined.display(),
                    norm_repo.display()
                )));
            }
            let rel = norm_joined
                .strip_prefix(&norm_repo)
                .map(Path::to_path_buf)
                .map_err(|_| {
                    CoreError::SafetyViolation(format!(
                        "writable_path '{}' escapes git worktree repo '{}'",
                        wp.display(),
                        norm_repo.display()
                    ))
                })?;
            RemappedWritablePath::WorktreeRel(rel)
        };

        if !mapped.contains(&item) {
            mapped.push(item);
        }
    }

    Ok(mapped)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemappedWritablePath {
    WorktreeRel(PathBuf),
    ExternalAbs(PathBuf),
}
