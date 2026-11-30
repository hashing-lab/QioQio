use super::*;

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                Some(Component::ParentDir) | None => {
                    stack.push(comp);
                }
                Some(Component::CurDir) => {}
            },
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.into_iter().collect()
    }
}

#[derive(Clone, Debug)]
enum OwnedComponent {
    Prefix(OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(OsString),
}

impl From<Component<'_>> for OwnedComponent {
    fn from(comp: Component<'_>) -> Self {
        match comp {
            Component::Prefix(p) => Self::Prefix(p.as_os_str().to_os_string()),
            Component::RootDir => Self::RootDir,
            Component::CurDir => Self::CurDir,
            Component::ParentDir => Self::ParentDir,
            Component::Normal(s) => Self::Normal(s.to_os_string()),
        }
    }
}

/// Resolves a path left-to-right component-by-component, following symlinks
/// (including dangling symlinks and symlinks discovered after collapsing `..`
/// over non-existent segments) while keeping non-existent suffixes lexically resolved.
pub(crate) fn canonicalize_with_nonexistent_tail(path: &Path) -> CoreResult<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut queue: VecDeque<OwnedComponent> = abs.components().map(OwnedComponent::from).collect();
    let mut resolved = PathBuf::new();
    let mut hops: usize = 0;

    while let Some(comp) = queue.pop_front() {
        match comp {
            OwnedComponent::Prefix(p) => resolved.push(p),
            OwnedComponent::RootDir => resolved.push(Component::RootDir.as_os_str()),
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => {
                if resolved.file_name().is_some() {
                    resolved.pop();
                }
            }
            OwnedComponent::Normal(seg) => {
                resolved.push(seg);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(CoreError::SafetyViolation(format!(
                                "symlink resolution exceeded {MAX_SYMLINK_HOPS} hops for '{}'",
                                path.display()
                            )));
                        }
                        let target = std::fs::read_link(&resolved)?;
                        if target.is_absolute() {
                            resolved.clear();
                        } else {
                            resolved.pop();
                        }
                        for target_comp in target.components().rev() {
                            queue.push_front(OwnedComponent::from(target_comp));
                        }
                    }
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) => {}
                    Err(err) => return Err(CoreError::Io(err)),
                }
            }
        }
    }

    if resolved.as_os_str().is_empty() {
        Ok(PathBuf::from(Component::RootDir.as_os_str()))
    } else {
        Ok(resolved)
    }
}

/// Strictly confines `req_cwd` inside `boundary_root` and rejects any `denied_paths`.
/// Escapes (via `..`, symlinks, or dangling symlinks) and denied paths fail with
/// `CoreError::SafetyViolation`; in-bounds missing directories fail with `CoreError::NotFound`.
pub(crate) fn resolve_confined_path(
    boundary_root: &Path,
    default_work_dir: &Path,
    req_cwd: Option<&Path>,
    denied_paths: &[PathBuf],
) -> CoreResult<PathBuf> {
    let canon_boundary = std::fs::canonicalize(boundary_root).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!(
                "sandbox boundary '{}' does not exist",
                boundary_root.display()
            ))
        } else {
            CoreError::Io(err)
        }
    })?;

    let raw_target = match req_cwd {
        None => default_work_dir.to_path_buf(),
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => default_work_dir.join(p),
    };

    let resolved = canonicalize_with_nonexistent_tail(&raw_target)?;
    if !resolved.starts_with(&canon_boundary) {
        return Err(CoreError::SafetyViolation(format!(
            "cwd '{}' resolves to '{}' outside sandbox boundary '{}'",
            raw_target.display(),
            resolved.display(),
            canon_boundary.display()
        )));
    }

    for denied in denied_paths {
        let abs_denied = if denied.is_absolute() {
            denied.clone()
        } else {
            canon_boundary.join(denied)
        };
        let resolved_denied = canonicalize_with_nonexistent_tail(&abs_denied)?;
        if resolved.starts_with(&resolved_denied) {
            return Err(CoreError::SafetyViolation(format!(
                "cwd '{}' is inside denied path '{}'",
                resolved.display(),
                resolved_denied.display()
            )));
        }
    }

    if !resolved.exists() {
        return Err(CoreError::NotFound(format!(
            "cwd '{}' does not exist",
            resolved.display()
        )));
    }
    if !resolved.is_dir() {
        return Err(CoreError::Sandbox(format!(
            "cwd '{}' is not a directory",
            resolved.display()
        )));
    }

    Ok(resolved)
}
