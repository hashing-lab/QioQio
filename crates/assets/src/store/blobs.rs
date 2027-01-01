use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{AssetError, AssetResult};

const IO_BUF_LEN: usize = 64 * 1024;

/// Validates a 64-char lowercase/hex SHA-256 string and returns its `(prefix, lower_hex)`.
pub(crate) fn parse_sha256_hex(raw: &str) -> AssetResult<(&'static str, String)> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AssetError::Validation(format!(
            "invalid sha256 digest '{raw}'"
        )));
    }
    let lower = trimmed.to_ascii_lowercase();
    let _ = &lower[..2];
    Ok(("", lower))
}

/// Returns `<store_root>/blobs/<sha256[0..2]>/<sha256>`.
pub(crate) fn blob_path_for_hex(store_root: &Path, sha256_lower: &str) -> PathBuf {
    let prefix = &sha256_lower[..2];
    store_root.join("blobs").join(prefix).join(sha256_lower)
}

/// Writes in-memory bytes atomically into content-addressed `blobs/<aa>/<sha256>`.
pub(crate) fn write_blob_from_bytes(
    store_root: &Path,
    bytes: &[u8],
    max_blob_bytes: u64,
) -> AssetResult<(String, u64)> {
    let size = bytes.len() as u64;
    if size > max_blob_bytes {
        return Err(AssetError::SizeLimitExceeded {
            size_bytes: size,
            max_bytes: max_blob_bytes,
        });
    }
    let mut reader = std::io::Cursor::new(bytes);
    write_blob_from_reader(store_root, &mut reader, max_blob_bytes)
}

/// Streams a file into content-addressed `blobs/<aa>/<sha256>` with SHA-256 deduplication.
pub(crate) fn write_blob_from_path(
    store_root: &Path,
    source_path: &Path,
    max_blob_bytes: u64,
) -> AssetResult<(String, u64)> {
    if let Ok(meta) = fs::metadata(source_path)
        && meta.is_file()
        && meta.len() > max_blob_bytes
    {
        return Err(AssetError::SizeLimitExceeded {
            size_bytes: meta.len(),
            max_bytes: max_blob_bytes,
        });
    }
    let file = File::open(source_path)?;
    let mut reader = BufReader::with_capacity(IO_BUF_LEN, file);
    write_blob_from_reader(store_root, &mut reader, max_blob_bytes)
}

fn write_blob_from_reader<R: Read>(
    store_root: &Path,
    reader: &mut R,
    max_blob_bytes: u64,
) -> AssetResult<(String, u64)> {
    let blobs_root = store_root.join("blobs");
    fs::create_dir_all(&blobs_root)?;

    let tmp_path = blobs_root.join(format!(".tmp-{}", Uuid::new_v4()));
    let write_res = (|| -> AssetResult<(String, u64)> {
        let tmp_file = File::create(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(IO_BUF_LEN, tmp_file);
        let mut hasher = Sha256::new();
        let mut buf = [0u8; IO_BUF_LEN];
        let mut total: u64 = 0;

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > max_blob_bytes {
                return Err(AssetError::SizeLimitExceeded {
                    size_bytes: total,
                    max_bytes: max_blob_bytes,
                });
            }
            hasher.update(&buf[..n]);
            writer.write_all(&buf[..n])?;
        }
        writer.flush()?;
        if let Ok(inner) = writer.into_inner() {
            let _ = inner.sync_all();
        }

        let digest = hasher.finalize();
        let hex = format!("{digest:x}");
        let shard_dir = blobs_root.join(&hex[..2]);
        fs::create_dir_all(&shard_dir)?;
        let dest = shard_dir.join(&hex);

        if dest.exists() {
            let _ = fs::remove_file(&tmp_path);
        } else if let Err(err) = fs::rename(&tmp_path, &dest) {
            if err.kind() == std::io::ErrorKind::AlreadyExists || dest.exists() {
                let _ = fs::remove_file(&tmp_path);
            } else {
                return Err(err.into());
            }
        }
        Ok((hex, total))
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Deletes `<store_root>/blobs/<aa>/<sha256>` only when zero `assets` rows still reference it.
pub(crate) fn delete_blob_if_unreferenced(
    store_root: &Path,
    sha256_hex: &str,
    remaining_refs: i64,
) -> AssetResult<()> {
    if remaining_refs > 0 {
        return Ok(());
    }
    if parse_sha256_hex(sha256_hex).is_err() {
        return Ok(());
    }
    let path = blob_path_for_hex(store_root, &sha256_hex.trim().to_ascii_lowercase());
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AssetError::Io(e)),
    }
}

/// Canonicalizes `raw_path`, rejecting NUL bytes, unresolvable `..` traversal escapes,
/// and paths outside `allowed_external_roots` (when configured).
pub(crate) fn validate_external_path(
    raw_path: &Path,
    allowed_external_roots: Option<&[PathBuf]>,
) -> AssetResult<PathBuf> {
    let raw_str = raw_path.to_string_lossy();
    if raw_str.trim().is_empty() {
        return Err(AssetError::InvalidPath(
            "external_path must not be empty".to_owned(),
        ));
    }
    if raw_str.contains('\0') {
        return Err(AssetError::InvalidPath(
            "external_path must not contain NUL bytes".to_owned(),
        ));
    }

    let canon = canonicalize_allowing_missing_tail(raw_path)?;

    if let Some(roots) = allowed_external_roots {
        let mut matched = false;
        for root in roots {
            let root_str = root.to_string_lossy();
            if root_str.trim().is_empty() || root_str.contains('\0') {
                continue;
            }
            let canon_root = canonicalize_allowing_missing_tail(root)?;
            if canon.starts_with(&canon_root) {
                matched = true;
                break;
            }
        }
        if !matched {
            return Err(AssetError::InvalidPath(format!(
                "external_path '{}' is outside allowed_external_roots",
                canon.display()
            )));
        }
    }

    Ok(canon)
}

fn canonicalize_allowing_missing_tail(path: &Path) -> AssetResult<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    match fs::canonicalize(&abs) {
        Ok(canon) => Ok(canon),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let comps: Vec<Component<'_>> = abs.components().collect();
            for prefix_len in (1..=comps.len()).rev() {
                let prefix: PathBuf = comps[..prefix_len].iter().collect();
                match fs::canonicalize(&prefix) {
                    Ok(mut base) => {
                        for comp in &comps[prefix_len..] {
                            match comp {
                                Component::ParentDir => {
                                    return Err(AssetError::InvalidPath(format!(
                                        "external_path '{}' contains unresolvable '..' traversal",
                                        path.display()
                                    )));
                                }
                                Component::CurDir => {}
                                Component::Normal(seg) => base.push(seg),
                                Component::RootDir | Component::Prefix(_) => {
                                    return Err(AssetError::InvalidPath(format!(
                                        "external_path '{}' has invalid path segment",
                                        path.display()
                                    )));
                                }
                            }
                        }
                        return Ok(base);
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => continue,
                    Err(err) => {
                        return Err(AssetError::InvalidPath(format!(
                            "cannot canonicalize ancestor '{}': {err}",
                            prefix.display()
                        )));
                    }
                }
            }
            Err(AssetError::InvalidPath(format!(
                "external_path '{}' has no existing ancestor directory",
                path.display()
            )))
        }
        Err(e) => Err(AssetError::InvalidPath(format!(
            "cannot canonicalize external_path '{}': {e}",
            path.display()
        ))),
    }
}
