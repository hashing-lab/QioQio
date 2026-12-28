//! Unified local-first Skill & MCP capability management (SSOT in `$QIOQIO_HOME` and workspace).
//!
//! Shared across `qioqio-cli`, `qioqio-desktop`, and runtime wiring so CLI subcommands,
//! Desktop UI, and live Harness / ACP sessions observe identical discovery, precedence,
//! secrets isolation (`0600`), trust ledger, and import semantics.

pub mod mcp;
pub mod skill_import;
pub mod skills;

#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use mcp::{
    ExternalMcpScannerHints, McpCatalogSnapshot, McpDiscoveryItem, McpImportOutcome,
    McpImportReport, McpJsonCandidate, McpProjectTrustEntry, McpSecretEntry, McpSecretsSummary,
    McpServerRecord, McpTransportKind, McpTrustLedger, ProjectMcpTrustState, ResolvedMcpServer,
    copy_external_mcp_to_qioqio, delete_mcp_secrets, delete_mcp_server, discover_all_mcp_servers,
    get_mcp_secrets_summary, import_mcp_json_candidates, is_project_mcp_trusted,
    parse_mcp_json_preview, resolve_runtime_mcp_configs, revoke_project_mcp_trust,
    set_mcp_enabled, set_mcp_secrets, trust_project_mcp, upsert_mcp_server,
};
pub use skill_import::{
    ParsedRemoteSkillUrl, RemoteSkillPreview, SkillImportOutcome, SkillImportReport,
    SkillUpdateStatus, apply_skill_update, check_skill_update, import_local_skills,
    import_zip_skills, install_remote_skills, parse_remote_skill_url, preview_local_skill_source,
    preview_remote_skill_source, preview_zip_skill_source,
};
pub use skills::{
    SkillCandidate, SkillEntry, SkillSourceSidecar, SkillStateDoc, copy_external_skill_to_qioqio,
    create_blank_skill, delete_owned_skill, discover_all_skills, disabled_skill_names_for_context,
    parse_skill_frontmatter, read_skill_markdown, set_skill_enabled, update_owned_skill,
};

/// Scope where a QioQio-managed Skill or MCP server is persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityScope {
    Global,
    Project,
}

impl CapabilityScope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

/// Origin classification for a discovered Skill or MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySourceKind {
    QioQioProject,
    QioQioGlobal,
    WorkspaceOther,
    ExternalReadOnly,
}

/// How same-scope name/slug conflicts are resolved during import/copy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Skip,
    Overwrite,
    Rename,
}

#[derive(Debug, thiserror::Error)]
pub enum CapabilityError {
    #[error("validation error: {0}")]
    Validation(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("read-only capability cannot be modified: {0}")]
    ReadOnly(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("security boundary error: {0}")]
    Security(String),
    #[error("network/remote error: {0}")]
    Remote(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type CapabilityResult<T> = Result<T, CapabilityError>;

/// Resolves the canonical `$QIOQIO_HOME` directory (defaults to `$HOME/.qioqio`).
#[must_use]
pub fn resolve_qioqio_home() -> PathBuf {
    crate::loader::QioqioHome::resolve(None)
}

/// Resolves the current OS user's home directory (`$HOME` / `$USERPROFILE`).
#[must_use]
pub fn resolve_user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Returns current UNIX epoch timestamp in milliseconds.
#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lowercase hex SHA-256 digest.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Validates and normalizes a filesystem-safe slug for skill folders and server names.
pub fn sanitize_slug(raw: &str) -> CapabilityResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CapabilityError::Validation(
            "name/slug cannot be empty".into(),
        ));
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut last_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if ch == '-' || ch == '_' {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let cleaned = out.trim_matches(['-', '_']).to_owned();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.len() > 80 {
        return Err(CapabilityError::Validation(format!(
            "invalid slug '{raw}' (use 1..80 ASCII letters, digits, '-' or '_')"
        )));
    }
    Ok(cleaned)
}

/// Generates a non-colliding slug (`foo` -> `foo-2`, `foo-3`, ...) given a predicate.
#[must_use]
pub fn unique_slug_with(base: &str, mut exists: impl FnMut(&str) -> bool) -> String {
    if !exists(base) {
        return base.to_owned();
    }
    for n in 2..=999 {
        let cand = format!("{base}-{n}");
        if !exists(&cand) {
            return cand;
        }
    }
    format!("{base}-{}", now_unix_ms())
}

/// Atomically writes `bytes` to `path` with private `0600` permissions on Unix.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> CapabilityResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("qioqio"),
        std::process::id(),
        now_unix_ms()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Atomically writes a standard (readable) file such as `SKILL.md` or `.mcp.json`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> CapabilityResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("qioqio"),
        std::process::id(),
        now_unix_ms()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, bytes)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Validates that `candidate` is strictly contained under `root` after canonicalization.
pub(crate) fn ensure_contained_under(root: &Path, candidate: &Path) -> CapabilityResult<PathBuf> {
    let root_canon = fs::canonicalize(root)?;
    let cand_canon = fs::canonicalize(candidate)?;
    if !cand_canon.starts_with(&root_canon) || cand_canon == root_canon {
        return Err(CapabilityError::Security(format!(
            "path '{}' escapes root '{}'",
            candidate.display(),
            root.display()
        )));
    }
    Ok(cand_canon)
}
