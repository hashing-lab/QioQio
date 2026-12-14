//! Zero-free-text, zero-extension-assumption execution provenance capture (`ExecutionProvenance`)
//! and [`PriorInvocationRecord`] persistence for `M14`.
//!
//! Captures ONLY payloads backed by real executed `ToolCall` + `ToolResult` event pairs:
//! 1. Regular UTF-8 files newly created inside ephemeral `$PWD` and explicitly referenced as
//!    non-redirection inputs by an executing tool invocation (no file-extension or shebang
//!    whitelists; unexecuted scratch files in `$PWD` are ignored and wiped with `$PWD`).
//! 2. Inline code/script payloads (structured code fields or command payloads above
//!    `min_inline_payload_bytes`).
//!
//! Payloads are deduplicated by standard SHA-256, stored read-only (`0o444`) under
//! `$QIOQIO_ARTIFACTS_DIR/invocations/<sha256>`, and indexed per normalized `CanonicalSurfaceKey`
//! in `M14` for compact cross-wave projection.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, EventLog, EventPayload, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;
use crate::state_bridge::consts::INVOCATIONS_SUBDIR;

use super::artifacts::load_artifacts;
use super::carrier::{
    ArtifactAliasIndex, CarrierKind, resolve_carrier_root, resolve_cell_carrier,
    sole_known_remote_host_from,
};
use super::governance::is_entry_stale;
use super::matrix::{FrontierCell, FrontierMatrix};
use super::policy::normalize_surface_identity;

pub const INVOCATION_KEY_PREFIX: &str = "frontier/invocation/";
pub const DEFAULT_MAX_INVOCATIONS_PER_SURFACE: usize = 12;
pub const DEFAULT_MIN_INLINE_PAYLOAD_BYTES: usize = 64;
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 256 * 1024;
pub const DEFAULT_OUTPUT_HEAD_CHARS: usize = 240;

/// Non-executing filesystem tools whose arguments create/inspect files rather than execute them.
const NON_EXECUTING_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "write",
    "write_file",
    "edit",
    "edit_file",
    "hashline_edit",
    "apply_patch",
    "list_dir",
    "ls",
    "glob",
    "find",
];

/// Structured code-carrying JSON argument keys captured regardless of `min_inline_payload_bytes`.
const STRUCTURED_CODE_ARG_KEYS: &[&str] = &["code", "script", "source"];

/// Command-carrying JSON argument keys captured when byte length >= `min_inline_payload_bytes`.
const COMMAND_ARG_KEYS: &[&str] = &["command", "cmd", "input"];

/// Configuration governing provenance archival and per-surface retention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceConfig {
    pub max_invocations_per_surface: usize,
    pub min_inline_payload_bytes: usize,
    pub max_payload_bytes: usize,
    pub output_head_chars: usize,
}

impl Default for ProvenanceConfig {
    fn default() -> Self {
        Self {
            max_invocations_per_surface: DEFAULT_MAX_INVOCATIONS_PER_SURFACE,
            min_inline_payload_bytes: DEFAULT_MIN_INLINE_PAYLOAD_BYTES,
            max_payload_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
            output_head_chars: DEFAULT_OUTPUT_HEAD_CHARS,
        }
    }
}

/// Bounded pointer to an immutable `EventLog` tool output slice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSliceRef {
    pub event_id: String,
    pub byte_len: usize,
    pub head_excerpt: String,
}

/// Pure objective metadata describing one real executed tool payload on a `CanonicalSurfaceKey`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorInvocationRecord {
    pub surface_key: String,
    pub tool_name: String,
    pub payload_sha256: String,
    /// Path relative to `$QIOQIO_ARTIFACTS_DIR` (e.g. `invocations/<sha256>`).
    pub payload_artifact_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub is_error: bool,
    pub output_byte_len: usize,
    pub output_head_slice: EventSliceRef,
    pub yielded_ledger_delta: bool,
    pub recorded_at: DateTime<Utc>,
}

/// Standard FIPS 180-4 SHA-256 hex digest (64 lowercase hex characters; zero `unsafe`).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let b = i * 4;
            *word = u32::from_be_bytes([chunk[b], chunk[b + 1], chunk[b + 2], chunk[b + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Captures a bounded snapshot of existing canonical regular file paths inside `dir` (depth `<= 2`)
/// when a worker reuses a non-isolated `$PWD` so pre-existing workspace files are never archived.
pub fn snapshot_existing_files(dir: &Path) -> BTreeSet<PathBuf> {
    fn walk(cur: &Path, depth: usize, out: &mut BTreeSet<PathBuf>) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name() == ".qioqio" {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    if let Ok(canon) = std::fs::canonicalize(&path) {
                        out.insert(canon);
                    }
                } else if meta.is_dir() {
                    walk(&path, depth + 1, out);
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, 0, &mut out);
    out
}

fn canonical_provenance_surface(surface_key: &str) -> String {
    let root = resolve_carrier_root(surface_key, &ArtifactAliasIndex::default());
    if root.canonical_surface.is_empty() {
        normalize_surface_identity(surface_key)
    } else {
        normalize_surface_identity(&root.canonical_surface)
    }
}

fn surface_invocation_prefix(surface_key: &str) -> String {
    let norm = canonical_provenance_surface(surface_key);
    let surface_hash = fnv1a_hex(norm.as_bytes());
    format!("{INVOCATION_KEY_PREFIX}{surface_hash}/")
}

fn invocation_storage_key(surface_key: &str, payload_sha256: &str) -> String {
    let short_sha = &payload_sha256[..payload_sha256.len().min(16)];
    format!("{}{short_sha}", surface_invocation_prefix(surface_key))
}

fn clip_excerpt(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        .collect();
    let trimmed = single_line.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn is_non_executing_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    NON_EXECUTING_TOOLS.contains(&lower.as_str())
}

fn is_output_redirection_token(token: &str) -> bool {
    matches!(
        token,
        ">" | ">>" | ">|" | "1>" | "1>>" | "2>" | "2>>" | "&>" | "&>>"
    )
}

/// Tokenizes an argument string into candidate path tokens while skipping targets that directly
/// follow shell output redirection operators (`>`, `>>`, `2>`, etc.).
fn extract_input_path_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for line in raw.lines() {
        for piece in line.split(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '|' | '&' | '(' | ')' | '`')
        }) {
            let tok = piece.trim();
            if tok.is_empty() {
                continue;
            }
            if is_output_redirection_token(tok) {
                skip_next = true;
                continue;
            }
            if skip_next {
                skip_next = false;
                continue;
            }
            // Handle fused redirection like `>memo.txt` or `>>memo.txt` without whitespace.
            if tok.starts_with('>') || tok.starts_with("1>") || tok.starts_with("2>") || tok.starts_with("&>") {
                continue;
            }
            // Handle `<file` input redirection or `key=path` flag assignments.
            let stripped = tok.trim_start_matches('<');
            if !stripped.is_empty() {
                out.push(stripped.to_owned());
            }
            if let Some((_, rhs)) = stripped.split_once('=')
                && !rhs.is_empty()
            {
                out.push(rhs.to_owned());
            }
        }
        skip_next = false;
    }
    out
}

fn collect_json_strings<'a>(
    key: Option<&'a str>,
    val: &'a Value,
    out: &mut Vec<(Option<&'a str>, &'a str)>,
) {
    match val {
        Value::String(s) => out.push((key, s.as_str())),
        Value::Array(items) => {
            for item in items {
                collect_json_strings(key, item, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                collect_json_strings(Some(k.as_str()), v, out);
            }
        }
        _ => {}
    }
}

fn resolve_referenced_cwd_files(
    args: &Value,
    worker_cwd: &Path,
    worker_cwd_canon: &Path,
    preexisting_files: &BTreeSet<PathBuf>,
    max_payload_bytes: usize,
) -> Vec<(PathBuf, Vec<u8>)> {
    let mut strings = Vec::new();
    collect_json_strings(None, args, &mut strings);
    let mut seen = BTreeSet::new();
    let mut matched = Vec::new();
    for (_, raw) in strings {
        for tok in extract_input_path_tokens(raw) {
            let candidate_raw = PathBuf::from(tok.trim_start_matches("./"));
            let candidate = if candidate_raw.is_absolute() {
                candidate_raw
            } else {
                worker_cwd.join(&candidate_raw)
            };
            let Ok(canon) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            let Ok(rel_to_cwd) = canon.strip_prefix(worker_cwd_canon) else {
                continue;
            };
            if rel_to_cwd.as_os_str().is_empty()
                || rel_to_cwd
                    .components()
                    .any(|c| c.as_os_str() == ".qioqio")
            {
                continue;
            }
            if preexisting_files.contains(&canon) || !seen.insert(canon.clone()) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&canon) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() as usize > max_payload_bytes {
                continue;
            }
            let Ok(bytes) = std::fs::read(&canon) else {
                continue;
            };
            if std::str::from_utf8(&bytes).is_ok() {
                matched.push((canon, bytes));
            }
        }
    }
    matched
}

fn extract_inline_payload(args: &Value, config: ProvenanceConfig) -> Option<Vec<u8>> {
    let mut strings = Vec::new();
    collect_json_strings(None, args, &mut strings);
    // 1. Structured code execution fields (`code`, `script`, `source`).
    for (k, s) in &strings {
        let trimmed = s.trim();
        if let Some(key) = k
            && STRUCTURED_CODE_ARG_KEYS.contains(&key.to_ascii_lowercase().as_str())
            && !trimmed.is_empty()
            && trimmed.len() <= config.max_payload_bytes
        {
            return Some(trimmed.as_bytes().to_vec());
        }
    }
    // 2. Inline / heredoc command strings exceeding `min_inline_payload_bytes`.
    for (k, s) in &strings {
        let trimmed = s.trim();
        if let Some(key) = k
            && COMMAND_ARG_KEYS.contains(&key.to_ascii_lowercase().as_str())
            && trimmed.len() >= config.min_inline_payload_bytes
            && trimmed.len() <= config.max_payload_bytes
        {
            return Some(trimmed.as_bytes().to_vec());
        }
    }
    None
}

fn set_readonly_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444))
    }
    #[cfg(not(unix))]
    {
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(path, perms)
    }
}

fn persist_invocation_payload_readonly(
    artifacts_dir: &Path,
    bytes: &[u8],
) -> CoreResult<(String, String)> {
    let sha = sha256_hex(bytes);
    let rel_path = format!("{INVOCATIONS_SUBDIR}/{sha}");
    let dest = artifacts_dir.join(&rel_path);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            CoreError::Blackboard(format!(
                "failed to create invocations dir '{}': {err}",
                parent.display()
            ))
        })?;
    }
    if !dest.exists() {
        let tmp_name = format!(".tmp_{}_{}", std::process::id(), &sha[..12]);
        let tmp_path = dest.parent().unwrap_or(artifacts_dir).join(tmp_name);
        std::fs::write(&tmp_path, bytes).map_err(|err| {
            CoreError::Blackboard(format!("failed to write invocation temp file: {err}"))
        })?;
        let _ = set_readonly_file(&tmp_path);
        if let Err(err) = std::fs::rename(&tmp_path, &dest) {
            let _ = std::fs::remove_file(&tmp_path);
            if !dest.exists() {
                return Err(CoreError::Blackboard(format!(
                    "failed to persist invocation payload '{}': {err}",
                    dest.display()
                )));
            }
        }
    }
    let _ = set_readonly_file(&dest);
    Ok((sha, rel_path))
}

/// Captures executed payloads from `probe_log` before ephemeral `$PWD` cleanup, archives them
/// read-only under `$QIOQIO_ARTIFACTS_DIR/invocations/<sha256>`, and persists objective
/// [`PriorInvocationRecord`] entries keyed by `surface_key` in `M14`.
#[allow(clippy::too_many_arguments)]
pub async fn capture_probe_invocations(
    store: &dyn BlackboardStore,
    probe_log: &dyn EventLog,
    artifacts_dir: &Path,
    worker_cwd: &Path,
    preexisting_files: &BTreeSet<PathBuf>,
    surface_key: &str,
    delta_call_ids: &HashSet<String>,
    author: &AgentId,
    config: ProvenanceConfig,
) -> CoreResult<Vec<PriorInvocationRecord>> {
    let Ok(events) = probe_log.all_events().await else {
        return Ok(Vec::new());
    };
    let worker_cwd_canon =
        std::fs::canonicalize(worker_cwd).unwrap_or_else(|_| worker_cwd.to_path_buf());

    let mut calls_by_id: HashMap<String, (String, Value)> = HashMap::new();
    let mut records = Vec::new();
    let mut archived_hashes = HashSet::new();

    for ev in &events {
        match &ev.payload {
            EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                calls_by_id.insert(call_id.as_str().to_owned(), (tool_name.clone(), arguments.clone()));
            }
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                let cid = call_id.as_str();
                let Some((call_tool, args)) = calls_by_id.get(cid) else {
                    continue;
                };
                if is_non_executing_tool(call_tool) || is_non_executing_tool(tool_name) {
                    continue;
                }
                let exit_code = output
                    .metadata
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .or_else(|| (!output.is_error).then_some(0));

                let file_payloads = resolve_referenced_cwd_files(
                    args,
                    worker_cwd,
                    &worker_cwd_canon,
                    preexisting_files,
                    config.max_payload_bytes,
                );

                let payloads: Vec<Vec<u8>> = if !file_payloads.is_empty() {
                    file_payloads.into_iter().map(|(_, b)| b).collect()
                } else {
                    extract_inline_payload(args, config).into_iter().collect()
                };

                for bytes in payloads {
                    let Ok((sha, rel_path)) =
                        persist_invocation_payload_readonly(artifacts_dir, &bytes)
                    else {
                        continue;
                    };
                    if !archived_hashes.insert(sha.clone()) {
                        continue;
                    }
                    let rec = PriorInvocationRecord {
                        surface_key: canonical_provenance_surface(surface_key),
                        tool_name: call_tool.clone(),
                        payload_sha256: sha.clone(),
                        payload_artifact_path: rel_path,
                        exit_code,
                        is_error: output.is_error,
                        output_byte_len: output.content.len(),
                        output_head_slice: EventSliceRef {
                            event_id: ev.id.to_string(),
                            byte_len: output.content.len(),
                            head_excerpt: clip_excerpt(&output.content, config.output_head_chars),
                        },
                        yielded_ledger_delta: delta_call_ids.contains(cid),
                        recorded_at: Utc::now(),
                    };
                    let entry = BlackboardEntry::new(
                        invocation_storage_key(surface_key, &sha),
                        BlackboardLayer::Core,
                        BlackboardEntryKind::Fact,
                        serde_json::to_value(&rec)?,
                        author.clone(),
                    );
                    store.write(entry).await?;
                    records.push(rec);
                }
            }
            _ => {}
        }
    }

    Ok(records)
}

/// Loads up to `limit` newest [`PriorInvocationRecord`] entries associated with `surface_key`,
/// verifying backing files exist in `artifacts_dir` when provided.
pub async fn load_prior_invocations_for_surface(
    store: &dyn BlackboardStore,
    surface_key: &str,
    artifacts_dir: Option<&Path>,
    limit: usize,
) -> CoreResult<Vec<PriorInvocationRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let prefix = surface_invocation_prefix(surface_key);
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(prefix),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<PriorInvocationRecord>(entry.value) {
            if let Some(dir) = artifacts_dir
                && !dir.join(&rec.payload_artifact_path).is_file()
            {
                continue;
            }
            out.push(rec);
        }
    }
    out.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| a.payload_sha256.cmp(&b.payload_sha256))
    });
    out.truncate(limit);
    Ok(out)
}

fn invocation_surface_carrier_key(
    surface_key: &str,
    alias_index: &ArtifactAliasIndex,
    sole_remote: Option<&str>,
) -> String {
    let root = resolve_carrier_root(surface_key, alias_index);
    if let Some(host) = root.matched_artifact_host {
        format!("host:{host}")
    } else if root.kind == CarrierKind::RelativeServiceRoute
        && let Some(host) = sole_remote
    {
        format!("host:{host}")
    } else {
        root.structural_carrier_key
    }
}

/// Loads up to `limit` newest [`PriorInvocationRecord`] entries for `cell`, prioritizing exact
/// surface matches first and then inheriting sibling invocations belonging to the same unified
/// carrier (`resolve_cell_carrier`) while preserving strict isolation across distinct carriers.
pub async fn load_prior_invocations_for_carrier(
    store: &dyn BlackboardStore,
    cell: &FrontierCell,
    artifacts_dir: Option<&Path>,
    limit: usize,
) -> CoreResult<Vec<PriorInvocationRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut exact =
        load_prior_invocations_for_surface(store, &cell.surface_key, artifacts_dir, limit).await?;
    if exact.len() >= limit {
        return Ok(exact);
    }

    let artifacts = load_artifacts(store).await.unwrap_or_default();
    let alias_index = ArtifactAliasIndex::from_records(&artifacts);
    let cells = FrontierMatrix::load_all(store).await.unwrap_or_default();
    let sole_remote = sole_known_remote_host_from(&cells, &artifacts);
    let target_carrier =
        resolve_cell_carrier(cell, &alias_index, sole_remote.as_deref()).carrier_key;
    let mut seen_sha: HashSet<String> = exact.iter().map(|r| r.payload_sha256.clone()).collect();

    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(INVOCATION_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut siblings = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        let Ok(rec) = serde_json::from_value::<PriorInvocationRecord>(entry.value) else {
            continue;
        };
        if seen_sha.contains(&rec.payload_sha256) {
            continue;
        }
        if invocation_surface_carrier_key(&rec.surface_key, &alias_index, sole_remote.as_deref())
            != target_carrier
        {
            continue;
        }
        if let Some(dir) = artifacts_dir
            && !dir.join(&rec.payload_artifact_path).is_file()
        {
            continue;
        }
        siblings.push(rec);
    }
    siblings.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| a.payload_sha256.cmp(&b.payload_sha256))
    });
    for rec in siblings {
        if exact.len() >= limit {
            break;
        }
        if seen_sha.insert(rec.payload_sha256.clone()) {
            exact.push(rec);
        }
    }
    Ok(exact)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn redirection_targets_are_excluded_from_input_tokens() {
        let tokens = extract_input_path_tokens("cat > memo.txt && ./runner_blob --mode=fast");
        assert!(!tokens.iter().any(|t| t.contains("memo.txt")));
        assert!(tokens.iter().any(|t| t == "./runner_blob"));
    }

    #[tokio::test]
    async fn load_prior_invocations_for_carrier_inherits_same_carrier_and_isolates_other_hosts() {
        use super::super::artifacts::{ArtifactCommitRequest, ArtifactKind, commit_artifact_in_workdir};
        use qioqio_core::{InMemoryBlackboardStore, InMemoryEventLog};

        let tmp = tempfile::tempdir().unwrap();
        let work_dir = tmp.path().join("round-1/work");
        let art_dir = tmp.path().join("artifacts");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&art_dir).unwrap();
        let artifact_file = work_dir.join("sample_item.dat");
        std::fs::write(&artifact_file, b"payload-bytes").unwrap();

        let bb = InMemoryBlackboardStore::new();
        let log = InMemoryEventLog::new();
        let saved = commit_artifact_in_workdir(
            &bb,
            Some(&log),
            &art_dir,
            Some(&work_dir),
            ArtifactCommitRequest {
                kind: ArtifactKind::BinarySample,
                source_path: artifact_file,
                target_host: Some("10.0.1.10:9105".to_owned()),
                label: None,
                evidence_event_id: "ev-art".to_owned(),
                tool_exit_code: Some(0),
                supersedes: None,
                author: AgentId::from_string("w1"),
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.origin_path.as_deref(), Some("sample_item.dat"));

        let (sha, rel_path) =
            persist_invocation_payload_readonly(&art_dir, b"run_probe --mode=1").unwrap();
        let rec = PriorInvocationRecord {
            surface_key: "sample_item.dat".to_owned(),
            tool_name: "bash_pty".to_owned(),
            payload_sha256: sha.clone(),
            payload_artifact_path: rel_path,
            exit_code: Some(0),
            is_error: false,
            output_byte_len: 12,
            output_head_slice: EventSliceRef {
                event_id: "ev-1".to_owned(),
                byte_len: 12,
                head_excerpt: "checked ok".to_owned(),
            },
            yielded_ledger_delta: false,
            recorded_at: Utc::now(),
        };
        bb.write(BlackboardEntry::new(
            invocation_storage_key("sample_item.dat", &sha),
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            serde_json::to_value(&rec).unwrap(),
            AgentId::from_string("w1"),
        ))
        .await
        .unwrap();

        let (sibling_cell, _) = FrontierMatrix::upsert_cell(
            &bb,
            "http://10.0.1.10:9105/download",
            "structure_and_surface",
            1.0,
            false,
            &AgentId::from_string("w1"),
        )
        .await
        .unwrap();
        let inherited =
            load_prior_invocations_for_carrier(&bb, &sibling_cell, Some(&art_dir), 8)
                .await
                .unwrap();
        assert_eq!(inherited.len(), 1);
        assert_eq!(inherited[0].payload_sha256, sha);

        let (unrelated_cell, _) = FrontierMatrix::upsert_cell(
            &bb,
            "http://10.0.1.99:9105/download",
            "structure_and_surface",
            1.0,
            false,
            &AgentId::from_string("w1"),
        )
        .await
        .unwrap();
        let isolated =
            load_prior_invocations_for_carrier(&bb, &unrelated_cell, Some(&art_dir), 8)
                .await
                .unwrap();
        assert!(isolated.is_empty());
    }
}
