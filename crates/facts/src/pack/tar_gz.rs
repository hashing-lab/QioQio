//! Deterministic pure-Rust POSIX `ustar` tar + gzip codec on top of `flate2`.
//!
//! Zero external `tar` crate required, zero `unsafe` code, deterministic headers (`mtime=0`,
//! `uid=0`, `gid=0`, sorted file paths), and fail-closed path traversal protection on decode.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::error::{FactError, FactResult};

const BLOCK_SIZE: usize = 512;
const MAX_ARCHIVE_ENTRY_BYTES: usize = 128 * 1024 * 1024; // 128 MiB per entry cap

/// Writes sorted `(relative_path -> bytes)` entries into a deterministic `.tar.gz` archive.
pub(crate) fn write_deterministic_tar_gz(
    dest: &Path,
    entries: &BTreeMap<String, Vec<u8>>,
) -> FactResult<u64> {
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension(format!(
        "ofpack.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let write_res = (|| -> FactResult<()> {
        let file = std::fs::File::create(&tmp)?;
        let mut gz = GzEncoder::new(file, Compression::default());

        for (name, data) in entries {
            validate_entry_name(name)?;
            let header = build_ustar_header(name, data.len() as u64)?;
            gz.write_all(&header)?;
            gz.write_all(data)?;
            let rem = data.len() % BLOCK_SIZE;
            if rem != 0 {
                let pad = [0u8; BLOCK_SIZE];
                gz.write_all(&pad[..BLOCK_SIZE - rem])?;
            }
        }

        // Two 512-byte zero blocks terminate a valid POSIX tar archive.
        gz.write_all(&[0u8; BLOCK_SIZE * 2])?;
        let file = gz.finish()?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res?;
    Ok(std::fs::metadata(dest)?.len())
}

/// Reads and validates a `.tar.gz` archive into a `(relative_path -> bytes)` map.
pub(crate) fn read_tar_gz(src: &Path) -> FactResult<BTreeMap<String, Vec<u8>>> {
    let file = std::fs::File::open(src)?;
    let max_uncompressed = (MAX_ARCHIVE_ENTRY_BYTES as u64).saturating_mul(2);
    let mut gz = GzDecoder::new(file).take(max_uncompressed.saturating_add(1));
    let mut raw = Vec::new();
    gz.read_to_end(&mut raw)?;
    if raw.len() as u64 > max_uncompressed {
        return Err(FactError::PackIntegrity(format!(
            "archive exceeds maximum uncompressed size ({max_uncompressed} bytes)"
        )));
    }

    let mut out = BTreeMap::new();
    let mut offset = 0usize;

    while offset + BLOCK_SIZE <= raw.len() {
        let hdr = &raw[offset..offset + BLOCK_SIZE];
        offset += BLOCK_SIZE;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        verify_header_checksum(hdr)?;

        let name_raw = read_cstr(&hdr[0..100]);
        let prefix_raw = read_cstr(&hdr[345..500]);
        let full_name = if prefix_raw.is_empty() {
            name_raw
        } else {
            format!("{prefix_raw}/{name_raw}")
        };
        let typeflag = hdr[156];
        let size = parse_octal(&hdr[124..136])? as usize;
        if size > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(FactError::PackIntegrity(format!(
                "archive entry '{full_name}' exceeds max allowed size ({size} bytes)"
            )));
        }
        let padded = size.div_ceil(BLOCK_SIZE) * BLOCK_SIZE;
        if offset + padded > raw.len() {
            return Err(FactError::PackIntegrity(format!(
                "truncated tar archive while reading '{full_name}'"
            )));
        }
        let body = &raw[offset..offset + size];
        offset += padded;

        // Only accept regular files (`0` or NUL) and directories (`5`). Reject symlinks/devices.
        match typeflag {
            b'0' | 0 => {
                let clean = sanitize_archive_path(&full_name)?;
                out.insert(clean, body.to_vec());
            }
            b'5' => {}
            other => {
                return Err(FactError::PackIntegrity(format!(
                    "disallowed tar entry type '{}' for '{}'",
                    other as char, full_name
                )));
            }
        }
    }

    Ok(out)
}

fn validate_entry_name(name: &str) -> FactResult<()> {
    if name.is_empty()
        || name.len() > 100
        || name.starts_with('/')
        || name.contains('\\')
        || name.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(FactError::PackIntegrity(format!(
            "invalid pack archive entry name '{name}'"
        )));
    }
    Ok(())
}

fn sanitize_archive_path(raw: &str) -> FactResult<String> {
    let trimmed = raw.trim_start_matches("./").trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.split('/').any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(FactError::PackIntegrity(format!(
            "unsafe archive entry path '{raw}'"
        )));
    }
    Ok(trimmed.to_owned())
}

fn build_ustar_header(name: &str, size: u64) -> FactResult<[u8; BLOCK_SIZE]> {
    let mut hdr = [0u8; BLOCK_SIZE];
    let name_bytes = name.as_bytes();
    if name_bytes.len() > 100 {
        return Err(FactError::PackIntegrity(format!(
            "tar entry name too long: '{name}'"
        )));
    }
    hdr[..name_bytes.len()].copy_from_slice(name_bytes);
    write_octal(&mut hdr[100..108], 0o644); // mode
    write_octal(&mut hdr[108..116], 0); // uid
    write_octal(&mut hdr[116..124], 0); // gid
    write_octal(&mut hdr[124..136], size); // size
    write_octal(&mut hdr[136..148], 0); // mtime = 0 (deterministic)
    hdr[148..156].fill(b' '); // checksum placeholder
    hdr[156] = b'0'; // regular file
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");

    let sum: u64 = hdr.iter().map(|&b| u64::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(chk.as_bytes());
    Ok(hdr)
}

fn write_octal(slot: &mut [u8], val: u64) {
    let width = slot.len() - 1;
    let formatted = format!("{val:0width$o}\0");
    let bytes = formatted.as_bytes();
    let copy_len = bytes.len().min(slot.len());
    slot[..copy_len].copy_from_slice(&bytes[..copy_len]);
}

fn read_cstr(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

fn parse_octal(slice: &[u8]) -> FactResult<u64> {
    let s = read_cstr(slice);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8)
        .map_err(|e| FactError::PackIntegrity(format!("invalid octal field '{trimmed}': {e}")))
}

fn verify_header_checksum(hdr: &[u8]) -> FactResult<()> {
    let expected = parse_octal(&hdr[148..156])?;
    let mut actual: u64 = 0;
    for (i, &b) in hdr.iter().enumerate() {
        actual += if (148..156).contains(&i) {
            u64::from(b' ')
        } else {
            u64::from(b)
        };
    }
    if actual != expected {
        return Err(FactError::PackIntegrity(format!(
            "tar header checksum mismatch (expected {expected:#o}, got {actual:#o})"
        )));
    }
    Ok(())
}
