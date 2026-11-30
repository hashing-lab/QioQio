use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

const MAX_SYMLINK_HOPS: usize = 40;
pub fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut queue: VecDeque<OsString> = abs
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let (mut resolved, mut hops) = (PathBuf::new(), 0usize);
    while let Some(seg) = queue.pop_front() {
        let s = seg.to_string_lossy();
        if s == "." {
            continue;
        }
        if s == ".." {
            if !resolved.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "parent traversal through nonexistent path",
                ));
            }
            if resolved.file_name().is_some() {
                resolved.pop();
            }
            continue;
        }
        resolved.push(&seg);
        if let Ok(meta) = std::fs::symlink_metadata(&resolved)
            && meta.file_type().is_symlink()
        {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "symlink loop",
                ));
            }
            let target = std::fs::read_link(&resolved)?;
            if target.is_absolute() {
                resolved.clear();
            } else {
                resolved.pop();
            }
            for tc in target.components().rev() {
                queue.push_front(tc.as_os_str().to_os_string());
            }
        }
    }
    Ok(if resolved.as_os_str().is_empty() {
        PathBuf::from(Component::RootDir.as_os_str())
    } else {
        resolved
    })
}
