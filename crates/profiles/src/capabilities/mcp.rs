//! Local-first MCP server catalog, standard `mcp.json` / `.mcp.json` persistence,
//! `0600` isolated secrets (`mcp-secrets.json`), local project trust ledger (`mcp-trust.json`),
//! external read-only discovery, JSON snippet import, and runtime config resolution.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::skills::canonical_workspace_key;
use super::{
    CapabilityError, CapabilityResult, CapabilityScope, CapabilitySourceKind, ConflictPolicy,
    now_unix_ms, resolve_user_home, sha256_hex, unique_slug_with, write_atomic,
    write_private_atomic,
};

pub const GLOBAL_MCP_FILE: &str = "mcp.json";
pub const PROJECT_MCP_FILE: &str = ".mcp.json";
pub const MCP_SECRETS_FILE: &str = "mcp-secrets.json";
pub const MCP_TRUST_FILE: &str = "mcp-trust.json";

/// MCP transport protocol supported across QioQio Native Harness, CLI, Desktop, and ACP.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    #[default]
    Stdio,
    StreamableHttp,
    Sse,
}

impl McpTransportKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
            Self::Sse => "sse",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stdio" => Some(Self::Stdio),
            "streamable_http" | "streamable-http" | "http" => Some(Self::StreamableHttp),
            "sse" => Some(Self::Sse),
            _ => None,
        }
    }
}

/// Non-secret MCP server configuration persisted in `mcp.json` / `.mcp.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerRecord {
    pub name: String,
    #[serde(default)]
    pub transport: McpTransportKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Declared env variable names (values stored in `0600` `mcp-secrets.json` or process env).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<String>,
    /// Declared HTTP header names (values stored in `0600` `mcp-secrets.json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_prefix: Option<String>,
    #[serde(default)]
    pub deferred: bool,
    #[serde(default)]
    pub disabled: bool,
    /// Opt-in ACP target agents (e.g. `["claude-code", "codex"]` or `["*"]`). Empty = Native only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_agents: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl McpServerRecord {
    pub fn validate(&self) -> CapabilityResult<()> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(CapabilityError::Validation(
                "MCP server name cannot be empty".into(),
            ));
        }
        match self.transport {
            McpTransportKind::Stdio => {
                if self
                    .command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none()
                {
                    return Err(CapabilityError::Validation(format!(
                        "stdio MCP server '{name}' requires a non-empty command"
                    )));
                }
            }
            McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
                let Some(url_str) = self
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Err(CapabilityError::Validation(format!(
                        "{} MCP server '{name}' requires a non-empty URL",
                        self.transport.as_str()
                    )));
                };
                let parsed = url::Url::parse(url_str).map_err(|e| {
                    CapabilityError::Validation(format!(
                        "invalid URL '{url_str}' for MCP server '{name}': {e}"
                    ))
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(CapabilityError::Validation(format!(
                        "MCP server '{name}' URL must use http:// or https://"
                    )));
                }
            }
        }
        for k in &self.env_keys {
            validate_key_only(k, "envKeys")?;
        }
        for k in &self.header_keys {
            validate_key_only(k, "headerKeys")?;
        }
        Ok(())
    }

    #[must_use]
    pub fn endpoint_display(&self) -> String {
        match self.transport {
            McpTransportKind::Stdio => {
                let cmd = self.command.as_deref().unwrap_or("");
                if self.args.is_empty() {
                    cmd.to_owned()
                } else {
                    format!("{cmd} {}", self.args.join(" "))
                }
            }
            McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
                self.url.clone().unwrap_or_default()
            }
        }
    }
}

fn validate_key_only(raw: &str, field: &str) -> CapabilityResult<()> {
    let t = raw.trim();
    if t.is_empty()
        || t.contains('=')
        || t.starts_with("sk-")
        || t.starts_with("Bearer ")
        || t.contains('\n')
    {
        return Err(CapabilityError::Validation(format!(
            "{field} must declare key names only (no secrets or '=' values): '{raw}'"
        )));
    }
    Ok(())
}

/// Private `0600` secrets entry for one MCP server (never written to `.mcp.json` or snapshots).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpSecretEntry {
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct McpSecretsDoc {
    version: u32,
    servers: BTreeMap<String, McpSecretEntry>,
}

/// Safe non-secret summary of which env/header keys have stored secret values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSecretsSummary {
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
}

/// Single workspace trust entry recorded in `$QIOQIO_HOME/mcp-trust.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProjectTrustEntry {
    pub sha256: String,
    pub trusted_at: u64,
}

/// Machine-local trust ledger (`$QIOQIO_HOME/mcp-trust.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpTrustLedger {
    pub version: u32,
    pub projects: BTreeMap<String, McpProjectTrustEntry>,
}

/// Evaluated trust status of `<workspace>/.mcp.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ProjectMcpTrustState {
    Missing,
    TrustedByLedger {
        sha256: String,
    },
    TrustedByLegacyFlag {
        sha256: String,
    },
    Untrusted {
        sha256: String,
        server_count: usize,
    },
    ChangedSinceTrust {
        expected_sha256: String,
        current_sha256: String,
        server_count: usize,
    },
    Invalid {
        reason: String,
    },
}

impl ProjectMcpTrustState {
    #[must_use]
    pub const fn is_trusted(&self) -> bool {
        matches!(
            self,
            Self::TrustedByLedger { .. } | Self::TrustedByLegacyFlag { .. }
        )
    }
}

/// Unified discovered MCP server entry across Project, Global, and External read-only sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDiscoveryItem {
    pub key: String,
    pub scope: Option<CapabilityScope>,
    pub source_kind: CapabilitySourceKind,
    pub source_label: String,
    pub read_only: bool,
    pub trusted: bool,
    pub config: McpServerRecord,
    pub config_path: PathBuf,
    pub secrets_summary: McpSecretsSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
}

/// Complete discovered MCP catalog including project `.mcp.json` trust status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpCatalogSnapshot {
    pub project_trust: Option<ProjectMcpTrustState>,
    pub project_mcp_path: Option<PathBuf>,
    pub global_mcp_path: PathBuf,
    pub servers: Vec<McpDiscoveryItem>,
}

/// Fully resolved MCP server config (including secret env/headers) ready to connect at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpServer {
    pub scope: CapabilityScope,
    pub record: McpServerRecord,
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub effective_cwd: Option<PathBuf>,
}

/// Parsed candidate from pasted JSON or `.mcp.json` file import before persistence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpJsonCandidate {
    pub record: McpServerRecord,
    pub secret_env: BTreeMap<String, String>,
    pub secret_headers: BTreeMap<String, String>,
    pub already_exists: bool,
}

/// Per-server outcome of an MCP import call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportOutcome {
    pub name: String,
    /// `"imported"` | `"skipped"` | `"error"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Report returned by [`import_mcp_json_candidates`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportReport {
    pub scope: String,
    pub imported: Vec<McpImportOutcome>,
    pub skipped: Vec<McpImportOutcome>,
    pub errors: Vec<McpImportOutcome>,
}

/// Optional test injection hints for external agent scan directories.
#[derive(Debug, Clone, Default)]
pub struct ExternalMcpScannerHints {
    pub user_home: Option<PathBuf>,
}

/// Returns the config file path for Global (`$QIOQIO_HOME/mcp.json`) or Project (`<ws>/.mcp.json`).
pub fn mcp_config_path_for_scope(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
) -> CapabilityResult<PathBuf> {
    match scope {
        CapabilityScope::Global => Ok(qioqio_home.join(GLOBAL_MCP_FILE)),
        CapabilityScope::Project => {
            let ws = workspace_root.ok_or_else(|| {
                CapabilityError::Validation(
                    "project scope requires an active workspace directory".into(),
                )
            })?;
            Ok(ws.join(PROJECT_MCP_FILE))
        }
    }
}

fn secret_storage_key(
    scope: CapabilityScope,
    workspace_root: Option<&Path>,
    server_name: &str,
) -> String {
    match scope {
        CapabilityScope::Global => format!("global::{}", server_name.trim()),
        CapabilityScope::Project => {
            let ws_key = workspace_root
                .map(canonical_workspace_key)
                .unwrap_or_default();
            format!("project::{}::{}", ws_key, server_name.trim())
        }
    }
}

fn load_secrets_doc(qioqio_home: &Path) -> McpSecretsDoc {
    let path = qioqio_home.join(MCP_SECRETS_FILE);
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<McpSecretsDoc>(&raw).ok())
        .unwrap_or(McpSecretsDoc {
            version: 1,
            servers: BTreeMap::new(),
        })
}

fn save_secrets_doc(qioqio_home: &Path, doc: &McpSecretsDoc) -> CapabilityResult<()> {
    let mut out = doc.clone();
    out.version = 1;
    let bytes = serde_json::to_vec_pretty(&out)?;
    write_private_atomic(&qioqio_home.join(MCP_SECRETS_FILE), &bytes)
}

/// Returns non-secret key summary for an MCP server's stored secrets.
#[must_use]
pub fn get_mcp_secrets_summary(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    server_name: &str,
) -> McpSecretsSummary {
    let doc = load_secrets_doc(qioqio_home);
    let key = secret_storage_key(scope, workspace_root, server_name);
    let entry = doc.servers.get(&key).or_else(|| doc.servers.get(server_name));
    match entry {
        Some(e) => McpSecretsSummary {
            env_keys: e.env.keys().cloned().collect(),
            header_keys: e.headers.keys().cloned().collect(),
        },
        None => McpSecretsSummary::default(),
    }
}

/// Sets or updates private `0600` secrets (`env` / `headers`) for an MCP server.
pub fn set_mcp_secrets(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    server_name: &str,
    entry: McpSecretEntry,
) -> CapabilityResult<McpSecretsSummary> {
    if server_name.trim().is_empty() {
        return Err(CapabilityError::Validation(
            "server name cannot be empty".into(),
        ));
    }
    let mut doc = load_secrets_doc(qioqio_home);
    let key = secret_storage_key(scope, workspace_root, server_name);
    if entry.env.is_empty() && entry.headers.is_empty() {
        doc.servers.remove(&key);
    } else {
        doc.servers.insert(key, entry.clone());
    }
    save_secrets_doc(qioqio_home, &doc)?;
    Ok(McpSecretsSummary {
        env_keys: entry.env.keys().cloned().collect(),
        header_keys: entry.headers.keys().cloned().collect(),
    })
}

/// Deletes stored private secrets for an MCP server.
pub fn delete_mcp_secrets(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    server_name: &str,
) -> CapabilityResult<()> {
    let mut doc = load_secrets_doc(qioqio_home);
    let key = secret_storage_key(scope, workspace_root, server_name);
    doc.servers.remove(&key);
    save_secrets_doc(qioqio_home, &doc)
}

fn load_trust_ledger(qioqio_home: &Path) -> McpTrustLedger {
    let path = qioqio_home.join(MCP_TRUST_FILE);
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<McpTrustLedger>(&raw).ok())
        .unwrap_or(McpTrustLedger {
            version: 1,
            projects: BTreeMap::new(),
        })
}

fn save_trust_ledger(qioqio_home: &Path, ledger: &McpTrustLedger) -> CapabilityResult<()> {
    let mut out = ledger.clone();
    out.version = 1;
    let bytes = serde_json::to_vec_pretty(&out)?;
    write_private_atomic(&qioqio_home.join(MCP_TRUST_FILE), &bytes)
}

/// Evaluates whether `<workspace>/.mcp.json` is trusted via local trust ledger or legacy `"trusted": true`.
#[must_use]
pub fn is_project_mcp_trusted(
    qioqio_home: &Path,
    workspace_root: &Path,
) -> ProjectMcpTrustState {
    let mcp_path = workspace_root.join(PROJECT_MCP_FILE);
    match fs::symlink_metadata(&mcp_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ProjectMcpTrustState::Missing;
        }
        Err(e) => {
            return ProjectMcpTrustState::Invalid {
                reason: format!("cannot inspect .mcp.json: {e}"),
            };
        }
        Ok(_) => {}
    }

    let Ok(canon_ws) = fs::canonicalize(workspace_root) else {
        return ProjectMcpTrustState::Invalid {
            reason: "cannot canonicalize workspace root".into(),
        };
    };
    let Ok(canon_mcp) = fs::canonicalize(&mcp_path) else {
        return ProjectMcpTrustState::Invalid {
            reason: "cannot canonicalize .mcp.json".into(),
        };
    };
    if !canon_mcp.starts_with(&canon_ws) || !canon_mcp.is_file() {
        return ProjectMcpTrustState::Invalid {
            reason: "refusing .mcp.json outside workspace root".into(),
        };
    }

    let Ok(raw_bytes) = fs::read(&canon_mcp) else {
        return ProjectMcpTrustState::Invalid {
            reason: "failed reading .mcp.json".into(),
        };
    };
    let current_sha = sha256_hex(&raw_bytes);
    let parsed: Value = match serde_json::from_slice(&raw_bytes) {
        Ok(v) => v,
        Err(e) => {
            return ProjectMcpTrustState::Invalid {
                reason: format!("invalid JSON in .mcp.json: {e}"),
            };
        }
    };
    let server_count = parsed
        .get("mcpServers")
        .or_else(|| parsed.get("servers"))
        .and_then(Value::as_object)
        .map_or(0, Map::len);

    let ledger = load_trust_ledger(qioqio_home);
    let ws_key = canon_ws.display().to_string();
    if let Some(entry) = ledger.projects.get(&ws_key) {
        if entry.sha256 == current_sha {
            return ProjectMcpTrustState::TrustedByLedger {
                sha256: current_sha,
            };
        }
        return ProjectMcpTrustState::ChangedSinceTrust {
            expected_sha256: entry.sha256.clone(),
            current_sha256: current_sha,
            server_count,
        };
    }

    if parsed.get("trusted").and_then(Value::as_bool) == Some(true) {
        return ProjectMcpTrustState::TrustedByLegacyFlag {
            sha256: current_sha,
        };
    }

    ProjectMcpTrustState::Untrusted {
        sha256: current_sha,
        server_count,
    }
}

/// Records the current `<workspace>/.mcp.json` SHA-256 hash as trusted in `$QIOQIO_HOME/mcp-trust.json`.
pub fn trust_project_mcp(
    qioqio_home: &Path,
    workspace_root: &Path,
) -> CapabilityResult<ProjectMcpTrustState> {
    let mcp_path = workspace_root.join(PROJECT_MCP_FILE);
    if !mcp_path.is_file() {
        return Err(CapabilityError::NotFound(format!(
            "no .mcp.json found at '{}'",
            mcp_path.display()
        )));
    }
    let canon_ws = fs::canonicalize(workspace_root)?;
    let canon_mcp = fs::canonicalize(&mcp_path)?;
    if !canon_mcp.starts_with(&canon_ws) {
        return Err(CapabilityError::Security(
            "refusing to trust .mcp.json outside workspace root".into(),
        ));
    }
    let bytes = fs::read(&canon_mcp)?;
    // Validate JSON syntax before trusting
    let _: Value = serde_json::from_slice(&bytes)?;
    let sha = sha256_hex(&bytes);
    let mut ledger = load_trust_ledger(qioqio_home);
    ledger.projects.insert(
        canon_ws.display().to_string(),
        McpProjectTrustEntry {
            sha256: sha.clone(),
            trusted_at: now_unix_ms(),
        },
    );
    save_trust_ledger(qioqio_home, &ledger)?;
    Ok(ProjectMcpTrustState::TrustedByLedger { sha256: sha })
}

/// Revokes machine-local trust for `<workspace>/.mcp.json`.
pub fn revoke_project_mcp_trust(
    qioqio_home: &Path,
    workspace_root: &Path,
) -> CapabilityResult<()> {
    let key = canonical_workspace_key(workspace_root);
    let mut ledger = load_trust_ledger(qioqio_home);
    ledger.projects.remove(&key);
    save_trust_ledger(qioqio_home, &ledger)
}

fn is_env_placeholder(val: &str) -> bool {
    let t = val.trim();
    t.starts_with("${") && t.ends_with('}') && t.len() > 3
}

type ParsedMcpJsonEntry = (
    McpServerRecord,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
);

/// Parses a single JSON server object (`command`/`url`/`args`/`env`/`headers`...) into a
/// sanitized [`McpServerRecord`] plus extracted inline secret `env` & `headers`.
fn parse_single_mcp_json_entry(
    name: &str,
    entry: &Map<String, Value>,
) -> CapabilityResult<ParsedMcpJsonEntry> {
    let url = entry
        .get("url")
        .or_else(|| entry.get("serverUrl"))
        .or_else(|| entry.get("endpoint"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let command = entry
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let explicit_transport = entry
        .get("transport")
        .or_else(|| entry.get("type"))
        .and_then(Value::as_str)
        .and_then(McpTransportKind::parse_str);

    let transport = match explicit_transport {
        Some(t) => t,
        None => {
            if let Some(ref u) = url {
                if u.to_ascii_lowercase().contains("/sse") {
                    McpTransportKind::Sse
                } else {
                    McpTransportKind::StreamableHttp
                }
            } else {
                McpTransportKind::Stdio
            }
        }
    };

    let args = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let cwd = entry
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut env_keys_set: BTreeSet<String> = BTreeSet::new();
    let mut secret_env: BTreeMap<String, String> = BTreeMap::new();
    if let Some(arr) = entry.get("envKeys").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            let k = v.trim();
            if !k.is_empty() && validate_key_only(k, "envKeys").is_ok() {
                env_keys_set.insert(k.to_owned());
            }
        }
    }
    if let Some(map) = entry.get("env").and_then(Value::as_object) {
        for (k, v) in map {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            env_keys_set.insert(key.to_owned());
            if let Some(val) = v.as_str()
                && !val.is_empty()
                && !is_env_placeholder(val)
            {
                secret_env.insert(key.to_owned(), val.to_owned());
            }
        }
    }

    let mut header_keys_set: BTreeSet<String> = BTreeSet::new();
    let mut secret_headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(arr) = entry.get("headerKeys").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            let k = v.trim();
            if !k.is_empty() && validate_key_only(k, "headerKeys").is_ok() {
                header_keys_set.insert(k.to_owned());
            }
        }
    }
    if let Some(map) = entry.get("headers").and_then(Value::as_object) {
        for (k, v) in map {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            header_keys_set.insert(key.to_owned());
            if let Some(val) = v.as_str()
                && !val.is_empty()
                && !is_env_placeholder(val)
            {
                secret_headers.insert(key.to_owned(), val.to_owned());
            }
        }
    }

    let tool_prefix = entry
        .get("toolPrefix")
        .or_else(|| entry.get("tool_prefix"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let deferred = entry
        .get("deferred")
        .or_else(|| entry.get("deferred_tools"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let disabled = entry
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            entry
                .get("enabled")
                .and_then(Value::as_bool)
                .map(|en| !en)
                .unwrap_or(false)
        });

    let target_agents = entry
        .get("targetAgents")
        .or_else(|| entry.get("target_agents"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let note = entry
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let rec = McpServerRecord {
        name: name.trim().to_owned(),
        transport,
        command,
        args,
        cwd,
        url,
        env_keys: env_keys_set.into_iter().collect(),
        header_keys: header_keys_set.into_iter().collect(),
        tool_prefix,
        deferred,
        disabled,
        target_agents,
        note,
    };
    rec.validate()?;
    Ok((rec, secret_env, secret_headers))
}

fn server_record_to_json_value(rec: &McpServerRecord) -> Value {
    let mut map = Map::new();
    map.insert("type".into(), json!(rec.transport.as_str()));
    match rec.transport {
        McpTransportKind::Stdio => {
            if let Some(cmd) = &rec.command {
                map.insert("command".into(), json!(cmd));
            }
            if !rec.args.is_empty() {
                map.insert("args".into(), json!(rec.args));
            }
            if let Some(cwd) = &rec.cwd {
                map.insert("cwd".into(), json!(cwd));
            }
        }
        McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
            if let Some(url) = &rec.url {
                map.insert("url".into(), json!(url));
            }
        }
    }
    if !rec.env_keys.is_empty() {
        // Store safe `${VAR}` placeholder refs so other standard MCP readers understand required keys
        // without ever persisting plaintext secret values into `mcp.json` / `.mcp.json`.
        let mut env_refs = Map::new();
        for k in &rec.env_keys {
            env_refs.insert(k.clone(), json!(format!("${{{k}}}")));
        }
        map.insert("env".into(), Value::Object(env_refs));
        map.insert("envKeys".into(), json!(rec.env_keys));
    }
    if !rec.header_keys.is_empty() {
        map.insert("headerKeys".into(), json!(rec.header_keys));
    }
    if let Some(prefix) = &rec.tool_prefix {
        map.insert("toolPrefix".into(), json!(prefix));
    }
    if rec.deferred {
        map.insert("deferred".into(), json!(true));
    }
    if rec.disabled {
        map.insert("disabled".into(), json!(true));
    }
    if !rec.target_agents.is_empty() {
        map.insert("targetAgents".into(), json!(rec.target_agents));
    }
    if let Some(note) = &rec.note {
        map.insert("note".into(), json!(note));
    }
    Value::Object(map)
}

fn read_mcp_file_records(path: &Path) -> Vec<McpServerRecord> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(servers) = doc
        .get("mcpServers")
        .or_else(|| doc.get("servers"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, val) in servers {
        if let Some(obj) = val.as_object()
            && let Ok((rec, _, _)) = parse_single_mcp_json_entry(name, obj)
        {
            out.push(rec);
        }
    }
    out
}

fn mutate_mcp_file(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    mutator: impl FnOnce(&mut Map<String, Value>) -> CapabilityResult<()>,
) -> CapabilityResult<PathBuf> {
    let path = mcp_config_path_for_scope(qioqio_home, workspace_root, scope)?;
    let mut root_obj: Map<String, Value> = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let mut servers_map = root_obj
        .remove("mcpServers")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    mutator(&mut servers_map)?;

    root_obj.insert("mcpServers".into(), Value::Object(servers_map));
    let bytes = serde_json::to_vec_pretty(&Value::Object(root_obj))?;
    match scope {
        CapabilityScope::Global => write_private_atomic(&path, &bytes)?,
        CapabilityScope::Project => {
            write_atomic(&path, &bytes)?;
            if let Some(ws) = workspace_root {
                let _ = trust_project_mcp(qioqio_home, ws)?;
            }
        }
    }
    Ok(path)
}

/// Inserts or updates an MCP server record in Global (`$QIOQIO_HOME/mcp.json`) or Project
/// (`<ws>/.mcp.json`) and optionally persists its `0600` secrets.
pub fn upsert_mcp_server(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    mut record: McpServerRecord,
    secrets: Option<McpSecretEntry>,
) -> CapabilityResult<PathBuf> {
    if let Some(ref sec) = secrets {
        let mut ek: BTreeSet<String> = record.env_keys.iter().cloned().collect();
        ek.extend(sec.env.keys().cloned());
        record.env_keys = ek.into_iter().collect();

        let mut hk: BTreeSet<String> = record.header_keys.iter().cloned().collect();
        hk.extend(sec.headers.keys().cloned());
        record.header_keys = hk.into_iter().collect();
    }
    record.validate()?;
    let name = record.name.trim().to_owned();
    let val = server_record_to_json_value(&record);
    let path = mutate_mcp_file(qioqio_home, workspace_root, scope, |servers| {
        servers.insert(name.clone(), val);
        Ok(())
    })?;
    if let Some(sec) = secrets {
        set_mcp_secrets(qioqio_home, workspace_root, scope, &name, sec)?;
    }
    Ok(path)
}

/// Enables or disables a QioQio-managed MCP server in Global or Project scope.
pub fn set_mcp_enabled(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    server_name: &str,
    enabled: bool,
) -> CapabilityResult<()> {
    let target = server_name.trim().to_owned();
    mutate_mcp_file(qioqio_home, workspace_root, scope, |servers| {
        let Some(entry) = servers.get_mut(&target).and_then(Value::as_object_mut) else {
            return Err(CapabilityError::NotFound(format!(
                "MCP server '{target}' not found in {} scope",
                scope.as_str()
            )));
        };
        if enabled {
            entry.remove("disabled");
        } else {
            entry.insert("disabled".into(), json!(true));
        }
        Ok(())
    })?;
    Ok(())
}

/// Removes an MCP server from Global or Project scope and cleans up its private secrets.
pub fn delete_mcp_server(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    server_name: &str,
) -> CapabilityResult<bool> {
    let target = server_name.trim().to_owned();
    let mut removed = false;
    mutate_mcp_file(qioqio_home, workspace_root, scope, |servers| {
        removed = servers.remove(&target).is_some();
        Ok(())
    })?;
    if removed {
        let _ = delete_mcp_secrets(qioqio_home, workspace_root, scope, &target);
    }
    Ok(removed)
}

/// Parses pasted JSON text or `.mcp.json` contents into preview candidates (splitting inline secrets).
pub fn parse_mcp_json_preview(
    raw_json: &str,
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    target_scope: CapabilityScope,
) -> CapabilityResult<Vec<McpJsonCandidate>> {
    let doc: Value = serde_json::from_str(raw_json.trim())
        .map_err(|e| CapabilityError::Validation(format!("invalid JSON: {e}")))?;
    let Some(obj) = doc.as_object() else {
        return Err(CapabilityError::Validation(
            "MCP JSON must be a JSON object".into(),
        ));
    };

    let existing_names: BTreeSet<String> =
        mcp_config_path_for_scope(qioqio_home, workspace_root, target_scope)
            .ok()
            .map(|p| read_mcp_file_records(&p))
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.name)
            .collect();

    let mut out = Vec::new();
    if let Some(servers) = obj
        .get("mcpServers")
        .or_else(|| obj.get("servers"))
        .and_then(Value::as_object)
    {
        for (name, val) in servers {
            let Some(entry) = val.as_object() else {
                return Err(CapabilityError::Validation(format!(
                    "MCP server '{name}' entry must be a JSON object"
                )));
            };
            let (record, secret_env, secret_headers) = parse_single_mcp_json_entry(name, entry)?;
            let already_exists = existing_names.contains(&record.name);
            out.push(McpJsonCandidate {
                record,
                secret_env,
                secret_headers,
                already_exists,
            });
        }
    } else if obj.contains_key("command") || obj.contains_key("url") {
        // Single server snippet pasted directly without outer `mcpServers` wrapper.
        let fallback_name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("imported-mcp");
        let (record, secret_env, secret_headers) =
            parse_single_mcp_json_entry(fallback_name, obj)?;
        let already_exists = existing_names.contains(&record.name);
        out.push(McpJsonCandidate {
            record,
            secret_env,
            secret_headers,
            already_exists,
        });
    } else {
        // Check if user pasted a direct map of `{ "<name>": { "command" | "url": ... } }`.
        let looks_like_map = !obj.is_empty()
            && obj.values().all(|v| {
                v.as_object()
                    .is_some_and(|m| m.contains_key("command") || m.contains_key("url"))
            });
        if looks_like_map {
            for (name, val) in obj {
                let entry = val.as_object().expect("checked");
                let (record, secret_env, secret_headers) =
                    parse_single_mcp_json_entry(name, entry)?;
                let already_exists = existing_names.contains(&record.name);
                out.push(McpJsonCandidate {
                    record,
                    secret_env,
                    secret_headers,
                    already_exists,
                });
            }
        } else {
            return Err(CapabilityError::Validation(
                "expected {\"mcpServers\": {...}}, {\"servers\": {...}}, or a server object with 'command'/'url'"
                    .into(),
            ));
        }
    }

    if out.is_empty() {
        return Err(CapabilityError::Validation(
            "no MCP servers found in JSON".into(),
        ));
    }
    Ok(out)
}

/// Persists selected [`McpJsonCandidate`] entries into target scope with explicit conflict resolution,
/// routing inline secret values safely into `0600` `$QIOQIO_HOME/mcp-secrets.json`.
pub fn import_mcp_json_candidates(
    candidates: &[McpJsonCandidate],
    selected_names: Option<&[String]>,
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    scope: CapabilityScope,
    conflict: ConflictPolicy,
) -> CapabilityResult<McpImportReport> {
    let filter: Option<BTreeSet<&str>> =
        selected_names.map(|l| l.iter().map(String::as_str).collect());
    let target_path = mcp_config_path_for_scope(qioqio_home, workspace_root, scope)?;
    let mut existing: BTreeSet<String> = read_mcp_file_records(&target_path)
        .into_iter()
        .map(|r| r.name)
        .collect();

    let mut report = McpImportReport {
        scope: scope.as_str().to_owned(),
        ..Default::default()
    };

    for cand in candidates {
        if let Some(ref set) = filter
            && !set.contains(cand.record.name.as_str())
        {
            continue;
        }
        let mut rec = cand.record.clone();
        if existing.contains(&rec.name) {
            match conflict {
                ConflictPolicy::Skip => {
                    report.skipped.push(McpImportOutcome {
                        name: rec.name,
                        status: "skipped".into(),
                        message: Some("already exists in target scope".into()),
                    });
                    continue;
                }
                ConflictPolicy::Overwrite => {}
                ConflictPolicy::Rename => {
                    rec.name = unique_slug_with(&rec.name, |c| existing.contains(c));
                }
            }
        }
        let sec = if cand.secret_env.is_empty() && cand.secret_headers.is_empty() {
            None
        } else {
            Some(McpSecretEntry {
                env: cand.secret_env.clone(),
                headers: cand.secret_headers.clone(),
            })
        };
        match upsert_mcp_server(qioqio_home, workspace_root, scope, rec.clone(), sec) {
            Ok(_) => {
                existing.insert(rec.name.clone());
                report.imported.push(McpImportOutcome {
                    name: rec.name,
                    status: "imported".into(),
                    message: None,
                });
            }
            Err(err) => {
                report.errors.push(McpImportOutcome {
                    name: rec.name,
                    status: "error".into(),
                    message: Some(err.to_string()),
                });
            }
        }
    }

    Ok(report)
}

/// Copies a read-only external scanned MCP server into QioQio-managed Global or Project scope.
pub fn copy_external_mcp_to_qioqio(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    source_record: &McpServerRecord,
    target_scope: CapabilityScope,
    conflict: ConflictPolicy,
) -> CapabilityResult<McpServerRecord> {
    let target_path = mcp_config_path_for_scope(qioqio_home, workspace_root, target_scope)?;
    let existing: BTreeSet<String> = read_mcp_file_records(&target_path)
        .into_iter()
        .map(|r| r.name)
        .collect();
    let mut rec = source_record.clone();
    if existing.contains(&rec.name) {
        match conflict {
            ConflictPolicy::Skip => {
                return Err(CapabilityError::Conflict(format!(
                    "MCP server '{}' already exists in {} scope",
                    rec.name,
                    target_scope.as_str()
                )));
            }
            ConflictPolicy::Overwrite => {}
            ConflictPolicy::Rename => {
                rec.name = unique_slug_with(&rec.name, |c| existing.contains(c));
            }
        }
    }
    upsert_mcp_server(qioqio_home, workspace_root, target_scope, rec.clone(), None)?;
    Ok(rec)
}

fn scan_external_read_only_mcps(home: &Path) -> Vec<(String, PathBuf, McpServerRecord)> {
    let mut out = Vec::new();

    // 1. Claude Code (`~/.claude.json`)
    let claude_json = home.join(".claude.json");
    if let Ok(raw) = fs::read_to_string(&claude_json)
        && let Ok(doc) = serde_json::from_str::<Value>(&raw)
        && let Some(servers) = doc.get("mcpServers").and_then(Value::as_object)
    {
        for (name, val) in servers {
            if let Some(obj) = val.as_object()
                && let Ok((rec, _, _)) = parse_single_mcp_json_entry(name, obj)
            {
                out.push(("claude-code".into(), claude_json.clone(), rec));
            }
        }
    }

    // 2. CodeBuddy (`~/.codebuddy/settings.json`)
    let cb_json = home.join(".codebuddy").join("settings.json");
    if let Ok(raw) = fs::read_to_string(&cb_json)
        && let Ok(doc) = serde_json::from_str::<Value>(&raw)
        && let Some(servers) = doc.get("mcpServers").and_then(Value::as_object)
    {
        for (name, val) in servers {
            if let Some(obj) = val.as_object()
                && let Ok((rec, _, _)) = parse_single_mcp_json_entry(name, obj)
            {
                out.push(("codebuddy".into(), cb_json.clone(), rec));
            }
        }
    }

    // 3. Codex (`~/.codex/config.toml` -> `[mcp_servers.<name>]`)
    let codex_toml = home.join(".codex").join("config.toml");
    if let Ok(raw) = fs::read_to_string(&codex_toml)
        && let Ok(doc) = raw.parse::<toml::Value>()
        && let Some(servers) = doc.get("mcp_servers").and_then(toml::Value::as_table)
    {
        for (name, val) in servers {
            if let Ok(json_val) = serde_json::to_value(val)
                && let Some(obj) = json_val.as_object()
                && let Ok((rec, _, _)) = parse_single_mcp_json_entry(name, obj)
            {
                out.push(("codex".into(), codex_toml.clone(), rec));
            }
        }
    }

    out
}

/// Discovers all MCP servers across Project (`.mcp.json`), Global (`$QIOQIO_HOME/mcp.json`),
/// and External read-only agent configs with precedence (`Project > Global > External`).
#[must_use]
pub fn discover_all_mcp_servers(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
) -> McpCatalogSnapshot {
    discover_all_mcp_servers_with_hints(
        qioqio_home,
        workspace_root,
        &ExternalMcpScannerHints {
            user_home: resolve_user_home(),
        },
    )
}

/// Testable variant allowing explicit OS home injection.
#[must_use]
pub fn discover_all_mcp_servers_with_hints(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    hints: &ExternalMcpScannerHints,
) -> McpCatalogSnapshot {
    let global_path = qioqio_home.join(GLOBAL_MCP_FILE);
    let project_path = workspace_root.map(|ws| ws.join(PROJECT_MCP_FILE));
    let project_trust = workspace_root.map(|ws| is_project_mcp_trusted(qioqio_home, ws));
    let project_is_trusted = project_trust
        .as_ref()
        .is_some_and(ProjectMcpTrustState::is_trusted);

    let mut winners: BTreeMap<String, String> = BTreeMap::new();
    let mut servers = Vec::new();

    // 1. Project `.mcp.json` (highest precedence)
    if let (Some(ws), Some(p_path)) = (workspace_root, project_path.as_ref()) {
        for rec in read_mcp_file_records(p_path) {
            let norm = rec.name.to_ascii_lowercase();
            let shadowed_by = winners.get(&norm).cloned();
            if shadowed_by.is_none() && project_is_trusted && !rec.disabled {
                winners.insert(norm, "project".into());
            }
            let secrets_summary =
                get_mcp_secrets_summary(qioqio_home, Some(ws), CapabilityScope::Project, &rec.name);
            servers.push(McpDiscoveryItem {
                key: format!("project:{}", rec.name),
                scope: Some(CapabilityScope::Project),
                source_kind: CapabilitySourceKind::QioQioProject,
                source_label: "project".into(),
                read_only: false,
                trusted: project_is_trusted,
                config: rec,
                config_path: p_path.clone(),
                secrets_summary,
                shadowed_by,
            });
        }
    }

    // 2. Global `$QIOQIO_HOME/mcp.json`
    for rec in read_mcp_file_records(&global_path) {
        let norm = rec.name.to_ascii_lowercase();
        let shadowed_by = winners.get(&norm).cloned();
        if shadowed_by.is_none() && !rec.disabled {
            winners.insert(norm, "global".into());
        }
        let secrets_summary =
            get_mcp_secrets_summary(qioqio_home, workspace_root, CapabilityScope::Global, &rec.name);
        servers.push(McpDiscoveryItem {
            key: format!("global:{}", rec.name),
            scope: Some(CapabilityScope::Global),
            source_kind: CapabilitySourceKind::QioQioGlobal,
            source_label: "global".into(),
            read_only: false,
            trusted: true,
            config: rec,
            config_path: global_path.clone(),
            secrets_summary,
            shadowed_by,
        });
    }

    // 3. External read-only agent configs (never mutated, never auto-executed by QioQio)
    if let Some(home) = hints.user_home.as_deref() {
        for (source_label, cfg_path, rec) in scan_external_read_only_mcps(home) {
            let norm = rec.name.to_ascii_lowercase();
            let shadowed_by = winners.get(&norm).cloned();
            servers.push(McpDiscoveryItem {
                key: format!("ext:{source_label}:{}", rec.name),
                scope: None,
                source_kind: CapabilitySourceKind::ExternalReadOnly,
                source_label,
                read_only: true,
                trusted: false,
                config: rec,
                config_path: cfg_path,
                secrets_summary: McpSecretsSummary::default(),
                shadowed_by,
            });
        }
    }

    McpCatalogSnapshot {
        project_trust,
        project_mcp_path: project_path,
        global_mcp_path: global_path,
        servers,
    }
}

fn normalize_agent_id(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude_code" | "acp:claude_code" => "claude-code".into(),
        "codex" | "codex-acp" | "acp:codex" => "codex".into(),
        "antigravity" | "agy" | "acp:antigravity" => "antigravity".into(),
        "codebuddy" | "zcode" | "zcode-acp-server" | "acp:zcode" => "codebuddy".into(),
        "pi" | "pi-acp" | "acp:pi" => "pi".into(),
        other => other.to_owned(),
    }
}

fn matches_agent_filter(target_agents: &[String], agent_id: &str) -> bool {
    if target_agents.is_empty() {
        return false;
    }
    let want = normalize_agent_id(agent_id);
    target_agents
        .iter()
        .any(|t| t.trim() == "*" || normalize_agent_id(t) == want)
}

/// Resolves enabled, trusted MCP servers (Project > Global) merged with their `0600` secrets
/// for live runtime execution in Native Harness (`agent_filter = None`) or opt-in ACP passthrough
/// (`agent_filter = Some("claude-code")`).
#[must_use]
pub fn resolve_runtime_mcp_configs(
    qioqio_home: &Path,
    workspace_root: Option<&Path>,
    untrusted_repo: bool,
    agent_filter: Option<&str>,
) -> Vec<ResolvedMcpServer> {
    let secrets_doc = load_secrets_doc(qioqio_home);
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    let mut resolved = Vec::new();

    let mut collect_scope = |scope: CapabilityScope, cfg_path: &Path, default_cwd: Option<&Path>| {
        for rec in read_mcp_file_records(cfg_path) {
            if rec.disabled {
                continue;
            }
            if let Some(agent_id) = agent_filter
                && !matches_agent_filter(&rec.target_agents, agent_id)
            {
                continue;
            }
            let norm = rec.name.to_ascii_lowercase();
            if !seen_names.insert(norm) {
                continue;
            }
            let skey = secret_storage_key(scope, workspace_root, &rec.name);
            let sec = secrets_doc
                .servers
                .get(&skey)
                .or_else(|| secrets_doc.servers.get(&rec.name));

            let mut env = BTreeMap::new();
            for key in &rec.env_keys {
                if let Some(val) = sec.and_then(|s| s.env.get(key)) {
                    env.insert(key.clone(), val.clone());
                } else if let Ok(val) = std::env::var(key) {
                    env.insert(key.clone(), val);
                }
            }
            if let Some(s) = sec {
                for (k, v) in &s.env {
                    env.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }

            let mut headers = BTreeMap::new();
            if let Some(s) = sec {
                for (k, v) in &s.headers {
                    headers.insert(k.clone(), v.clone());
                }
            }

            let effective_cwd = rec
                .cwd
                .as_deref()
                .map(|c| {
                    let p = PathBuf::from(c);
                    if p.is_absolute() {
                        p
                    } else if let Some(base) = default_cwd {
                        base.join(p)
                    } else {
                        p
                    }
                })
                .or_else(|| default_cwd.map(Path::to_path_buf));

            resolved.push(ResolvedMcpServer {
                scope,
                record: rec,
                env,
                headers,
                effective_cwd,
            });
        }
    };

    // 1. Project `.mcp.json` (only if not untrusted_repo AND explicitly trusted)
    if !untrusted_repo
        && let Some(ws) = workspace_root
        && is_project_mcp_trusted(qioqio_home, ws).is_trusted()
    {
        let proj_path = ws.join(PROJECT_MCP_FILE);
        collect_scope(CapabilityScope::Project, &proj_path, Some(ws));
    }

    // 2. Global `$QIOQIO_HOME/mcp.json`
    let global_path = qioqio_home.join(GLOBAL_MCP_FILE);
    collect_scope(CapabilityScope::Global, &global_path, workspace_root);

    resolved
}
