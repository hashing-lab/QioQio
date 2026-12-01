//! Denylist detection helpers for the `guard` (denylist-only) sandbox tier: cloud
//! metadata targets, system directories, and the path utilities shared by the
//! tool-call interception flow.
//!
//! `guard` mode has no allowlist to maintain — these are the only places it ever
//! says "no" at the app layer, and every one of them escalates to the user instead
//! of hard-blocking an interactive session.

use std::path::{Path, PathBuf};

use qioqio_sandbox::is_cloud_metadata_host;
use serde_json::Value;

/// The exact cloud-metadata literals from the guard spec. Substring-scanned against
/// the raw tool arguments so URL-embedded forms (`http://169.254.169.254/latest/…`)
/// are caught too.
pub(crate) const METADATA_IP_LITERALS: [&str; 4] = [
    "169.254.169.254",
    "100.100.100.200",
    "fd00:ec2::254",
    "fd20:ce::254",
];

/// System directories whose writes are HighRisk at the app layer (mirrors the OS
/// deny-write list; `/System` is macOS-only).
pub(crate) fn system_deny_write_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["/etc", "/usr", "/bin", "/sbin"]
        .iter()
        .map(PathBuf::from)
        .collect();
    if cfg!(target_os = "macos") {
        roots.push(PathBuf::from("/System"));
    }
    roots
}

/// Returns the cloud-metadata target (IP or host literal) referenced anywhere in the
/// tool arguments, if any. Scanning the serialized JSON keeps this tool-agnostic:
/// `bash_pty` command text, `fetch` URLs and structured args all match.
pub(crate) fn metadata_target_in_args(args: &Value) -> Option<String> {
    let text = args.to_string();
    for literal in METADATA_IP_LITERALS {
        if text.contains(literal) {
            return Some((*literal).to_owned());
        }
    }
    for token in text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':'))
    {
        let clean = token.trim_end_matches('.');
        if is_cloud_metadata_host(clean) {
            return Some(clean.to_owned());
        }
    }
    None
}

pub(crate) fn expand_tilde(raw: &Path) -> PathBuf {
    let s = raw.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        return super::config::home_dir().join(rest);
    }
    raw.to_path_buf()
}

/// Expands `~` and joins work-dir-relative candidates against the tool work dir.
pub(crate) fn resolve_candidate(raw: &str, work_dir: &Path) -> PathBuf {
    let expanded = expand_tilde(Path::new(raw));
    if expanded.is_absolute() {
        expanded
    } else {
        work_dir.join(&expanded)
    }
}

/// Extracts candidate filesystem paths from tool arguments, including unified-diff and
/// `*** Add/Update/Delete File:` targets emitted by `apply_patch`.
pub(crate) fn extract_candidate_paths(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["path", "file_path", "target", "cwd", "dir", "file"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            out.push(s.to_owned());
        }
    }
    if let Some(patch) = args.get("patch").and_then(Value::as_str) {
        for line in patch.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed
                .strip_prefix("*** Update File: ")
                .or_else(|| trimmed.strip_prefix("*** Add File: "))
                .or_else(|| trimmed.strip_prefix("*** Delete File: "))
            {
                out.push(rest.trim().to_owned());
            } else if let Some(rest) = trimmed.strip_prefix("+++ ") {
                let target = rest.split_whitespace().next().unwrap_or("").trim();
                let clean = target.strip_prefix("b/").unwrap_or(target);
                if !clean.is_empty() && clean != "/dev/null" && !clean.starts_with('/') {
                    out.push(clean.to_owned());
                }
            }
        }
    }
    out
}

pub(crate) fn is_denied_path(raw: &str, denied: &[PathBuf]) -> bool {
    let p = Path::new(raw);
    for d in denied {
        if p == d
            || p.ends_with(d)
            || p.file_name().is_some_and(|f| f == d.as_os_str())
        {
            return true;
        }
    }
    false
}

pub(crate) fn path_is_under(candidate: &Path, root: &Path) -> bool {
    candidate.starts_with(root)
}

pub(crate) fn lexical_normalize_under(base: &Path, rule: &Path) -> PathBuf {
    let joined = if rule.is_absolute() {
        rule.to_path_buf()
    } else {
        base.join(rule)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::Prefix(p) => out.push(p.as_os_str()),
            std::path::Component::RootDir => out.push(std::path::Component::RootDir.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(s) => out.push(s),
        }
    }
    std::fs::canonicalize(&out).unwrap_or(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_literals_are_detected_in_any_tool_args() {
        assert_eq!(
            metadata_target_in_args(&json!({
                "command": "curl -s http://169.254.169.254/latest/meta-data/iam/security-credentials/"
            })),
            Some("169.254.169.254".to_owned())
        );
        assert_eq!(
            metadata_target_in_args(&json!({ "url": "http://100.100.100.200/top.txt" })),
            Some("100.100.100.200".to_owned())
        );
        assert_eq!(
            metadata_target_in_args(&json!({ "url": "http://[fd00:ec2::254]/x" })),
            Some("fd00:ec2::254".to_owned())
        );
        assert_eq!(
            metadata_target_in_args(&json!({ "cmd": "curl http://metadata.google.internal/computeMetadata/v1/" })),
            Some("metadata.google.internal".to_owned())
        );
        assert_eq!(
            metadata_target_in_args(&json!({ "command": "cargo test" })),
            None,
            "ordinary commands never match"
        );
    }

    #[test]
    fn system_roots_cover_spec_dirs_and_macos_only_system() {
        let roots = system_deny_write_roots();
        for sys in ["/etc", "/usr", "/bin", "/sbin"] {
            assert!(roots.iter().any(|r| r == Path::new(sys)), "missing {sys}");
        }
        assert_eq!(
            roots.iter().any(|r| r == Path::new("/System")),
            cfg!(target_os = "macos")
        );
    }

    #[test]
    fn candidate_resolution_expands_tilde_and_relative_paths() {
        let resolved = resolve_candidate("~/notes.txt", Path::new("/tmp/ws"));
        assert!(resolved.is_absolute() && resolved.ends_with("notes.txt"));
        assert_eq!(
            resolve_candidate("src/lib.rs", Path::new("/tmp/ws")),
            PathBuf::from("/tmp/ws/src/lib.rs")
        );
    }
}
