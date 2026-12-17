//! Unified, domain-agnostic carrier root canonicalization, safe artifact alias indexing,
//! and provenance-aware active carrier cardinality accounting for `M14`.
//!
//! Solves two structural fragmentation bugs without domain wordlists or file-extension whitelists:
//! 1. **Scheme/path/sub-anchor aliasing**: `artifact:foo`, `artifact://foo`, `file:./foo`,
//!    `file:///tmp/foo`, `foo::sym`, and `foo#sec` collapse onto one canonical carrier root
//!    (`foo`) while preserving multi-directory workspace isolation (`src/a/mod.rs` != `src/b/mod.rs`).
//! 2. **Provenance-aware carrier folding**: a local artifact derived from a remote host (via
//!    `ArtifactRecord.target_host` or explicit cell provenance metadata) shares that origin's
//!    `carrier_key` for queue-competition & Focus accounting while retaining an isolated local
//!    `host_lock_key` so mutating locks never collide across hosts and local files.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use qioqio_core::{BlackboardStore, CoreResult};
use serde::{Deserialize, Serialize};

use super::artifacts::{ArtifactRecord, artifact_display_name, load_artifacts};
use super::coalesce::{ShortToken, split_carrier_and_sub_anchor};
use super::dimensions::{
    SurfaceCanonicalizationMode, canonicalize_surface_key_structural,
    canonicalize_surface_key_with_mode, extract_target_host, hosts_match, normalize_host_key,
    strip_default_port_for_scheme,
};
use super::matrix::{DEFAULT_MAX_ENV_ERROR_RETRIES, FrontierCell, FrontierCellState, FrontierTrust};
use super::policy::{FrontierWavePhase, is_expandable_scoped_cell};

/// URI/prefix schemes denoting local filesystem/artifact locators rather than network authorities.
/// Non-local schemes (`http`, `https`, `ssh`, `tcp`, `exec`, `unix`, `pipe`, etc.) are untouched.
pub const LOCAL_LOCATOR_SCHEMES: [&str; 3] = ["artifact", "file", "local"];

/// Shared origin lock key assigned to hostless relative service routes (`GET /`, `/api`).
pub const DEFAULT_ORIGIN_HOST_KEY: &str = "__default_origin__";

/// Ephemeral worker scratch path marker stripped during lexical normalization.
const WORKER_SCRATCH_MARKER: &str = ".qioqio/worker_scratch/worker-";

/// High-level structural classification of a frontier carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CarrierKind {
    RemoteEndpoint,
    RelativeServiceRoute,
    LocalArtifact,
}

/// Canonical decomposition of an arbitrary raw surface identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarrierRoot {
    pub kind: CarrierKind,
    /// Canonical surface key (scheme-stripped & lexically normalized for local artifacts;
    /// RFC-3986 structurally canonicalized for remote/relative routes).
    pub canonical_surface: String,
    /// Structural carrier key prior to cross-table provenance folding (`host:<h>`,
    /// `origin:__default_origin__`, or `local:<norm>`).
    pub structural_carrier_key: String,
    /// Explicit remote authority (`host[:port]`) when `kind == RemoteEndpoint`.
    pub explicit_host: Option<String>,
    /// Extracted intra-carrier sub-anchor (`::sym` or `#anchor`), if present.
    pub sub_anchor: Option<ShortToken>,
    /// Matched artifact provenance host from [`ArtifactAliasIndex`], if any.
    pub matched_artifact_host: Option<String>,
    /// True when the input matched an indexed [`ArtifactRecord`].
    pub matched_artifact: bool,
}

/// Resolved scheduling binding for a [`FrontierCell`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellCarrierBinding {
    pub kind: CarrierKind,
    /// Competition & carrier-cardinality key (folds provenance-linked artifacts into `host:<h>`).
    pub carrier_key: String,
    /// Per-host mutating lock key (local artifacts stay `local:<norm>` for lock isolation).
    pub host_lock_key: String,
    /// Canonical surface identity (lowercased, local-scheme stripped, lexically normalized).
    pub canonical_surface: String,
    /// Resolved remote provenance host, if known.
    pub provenance_host: Option<String>,
}

/// Returns `true` when `scheme` is a local locator scheme (`artifact`, `file`, `local`).
pub fn is_local_locator_scheme(scheme: &str) -> bool {
    let trimmed = scheme.trim();
    LOCAL_LOCATOR_SCHEMES
        .iter()
        .any(|s| s.eq_ignore_ascii_case(trimmed))
}

/// Peels up to two leading local locator schemes (`artifact:`, `artifact://`, `file:`,
/// `file://`, `file://localhost/`, `local:`, `local://`) without touching remote or execution
/// schemes (`http://`, `exec://`, `unix:`, `pipe:`, or `pkg::sym`).
pub fn strip_local_locator_scheme(raw: &str) -> (&str, bool) {
    let mut cur = raw.trim();
    let mut stripped = false;
    for _ in 0..2 {
        if let Some((scheme, rest)) = cur.split_once("://") {
            if is_local_locator_scheme(scheme) {
                let next = if scheme.eq_ignore_ascii_case("file") {
                    strip_file_localhost_authority(rest)
                } else {
                    rest
                };
                if !next.is_empty() {
                    cur = next;
                    stripped = true;
                    continue;
                }
            }
            break;
        }
        if let Some(colon_idx) = cur.find(':') {
            // Preserve `::` namespace separators (`pkg::mod`).
            if cur.as_bytes().get(colon_idx + 1) == Some(&b':') {
                break;
            }
            let scheme = &cur[..colon_idx];
            if is_local_locator_scheme(scheme) {
                let rest = cur[colon_idx + 1..].trim_start();
                if !rest.is_empty() {
                    cur = rest;
                    stripped = true;
                    continue;
                }
            }
        }
        break;
    }
    (cur, stripped)
}

fn strip_file_localhost_authority(rest: &str) -> &str {
    if rest.len() >= 10
        && rest[..9].eq_ignore_ascii_case("localhost")
        && rest.as_bytes().get(9) == Some(&b'/')
    {
        &rest[9..]
    } else {
        rest
    }
}

/// Pure POSIX lexical path normalization without filesystem I/O:
/// - converts `\` to `/`, collapses duplicate `/`, resolves `.` and `..`;
/// - strips ephemeral `*/.qioqio/worker_scratch/worker-<id>/` prefixes;
/// - preserves non-local `scheme://...` prefixes intact (e.g. `exec://artifact.bin`).
pub fn normalize_local_carrier_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let norm_rest = normalize_posix_lexical(rest);
        return format!("{}://{}", scheme.to_ascii_lowercase(), norm_rest);
    }
    normalize_posix_lexical(trimmed)
}

fn normalize_posix_lexical(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let stripped_scratch = strip_worker_scratch_prefix(&replaced);
    let is_abs = stripped_scratch.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in stripped_scratch.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = stack.last()
                && *last != ".."
            {
                stack.pop();
            } else if !is_abs {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }
    if stack.is_empty() {
        if is_abs {
            "/".to_owned()
        } else {
            String::new()
        }
    } else if is_abs {
        format!("/{}", stack.join("/"))
    } else {
        stack.join("/")
    }
}

fn strip_worker_scratch_prefix(path: &str) -> &str {
    for marker in [WORKER_SCRATCH_MARKER, ".qioqio/worker_scratch/lane-"] {
        if let Some(idx) = path.find(marker) {
            let after_marker = &path[idx + marker.len()..];
            if let Some(slash_idx) = after_marker.find('/') {
                let tail = &after_marker[slash_idx + 1..];
                if !tail.is_empty() {
                    return tail;
                }
            }
        }
    }
    path
}

/// Returns `true` when `surface_key` is a hostless relative service route (`GET /`, `POST /items`,
/// `/health`, `/search?q=1`) rather than an explicit-host URI or a local cohesive file/artifact.
pub fn is_relative_service_route(surface_key: &str) -> bool {
    let raw = surface_key.trim();
    if raw.is_empty() {
        return false;
    }
    let (_, had_local_scheme) = strip_local_locator_scheme(raw);
    if had_local_scheme || extract_target_host(raw).is_some() {
        return false;
    }
    if let Some((verb, rest)) = raw.split_once(' ')
        && !verb.is_empty()
        && verb.bytes().all(|b| b.is_ascii_uppercase())
        && rest.trim_start().starts_with('/')
    {
        return true;
    }
    if raw.contains('?') {
        return true;
    }
    if raw.starts_with('/') {
        if is_ephemeral_or_artifact_dir(raw) {
            return false;
        }
        let last_seg = raw.rsplit('/').next().unwrap_or("");
        return !last_seg.contains('.');
    }
    false
}

/// Returns `true` when a normalized path lives inside a transient OS temp directory or campaign
/// artifacts directory where basename-based deduplication is safe (never workspace `src/a/...`).
pub fn is_ephemeral_or_artifact_dir(norm_path: &str) -> bool {
    let low = norm_path.to_ascii_lowercase();
    low.starts_with("/tmp/")
        || low.starts_with("/var/tmp/")
        || low.starts_with("/dev/shm/")
        || low.starts_with("artifacts/")
        || low.contains("/artifacts/")
        || low.starts_with(".qioqio/")
        || low.contains("/.qioqio/")
}

#[derive(Clone, Debug)]
struct AliasTarget {
    canonical_name: String,
    target_host: Option<String>,
    content_hash: String,
}

/// Safe read-only index built from `M14` [`ArtifactRecord`] entries for resolving local carrier
/// aliases across `artifact_id`, `rel_path`, `origin_path`, and unique basenames.
///
/// Multi-segment workspace paths (e.g. `src/a/mod.rs` vs `src/b/mod.rs`) are NEVER collapsed
/// by basename; basename fallback applies exclusively to bare single-segment names or files
/// located inside ephemeral temp / campaign artifact directories, and only when the basename
/// maps unambiguously to a single `content_hash`.
#[derive(Clone, Debug, Default)]
pub struct ArtifactAliasIndex {
    by_exact: HashMap<String, AliasTarget>,
    by_rel_suffix: Vec<(String, AliasTarget)>,
    by_origin: HashMap<String, AliasTarget>,
    by_unique_basename: HashMap<String, Option<AliasTarget>>,
}

impl ArtifactAliasIndex {
    pub fn from_records(records: &[ArtifactRecord]) -> Self {
        let mut idx = Self::default();
        // Records are typically newest-first; iterate oldest-first so newer metadata wins on exact
        // duplicates while preserving deterministic ambiguity checks across distinct content hashes.
        for rec in records.iter().rev() {
            let origin_norm = rec
                .origin_path
                .as_deref()
                .map(normalize_local_carrier_path)
                .filter(|p| !p.is_empty());
            // Preserve multi-segment non-ephemeral workspace paths (e.g. `src/a/mod.rs`) so
            // sibling directories with identical basenames never collapse onto a bare filename.
            let canonical_name = match origin_norm.as_deref() {
                Some(orig) if orig.contains('/') && !is_ephemeral_or_artifact_dir(orig) => {
                    orig.to_owned()
                }
                _ => artifact_display_name(rec),
            };
            if canonical_name.is_empty() {
                continue;
            }
            let target = AliasTarget {
                canonical_name: canonical_name.clone(),
                target_host: rec.target_host.clone(),
                content_hash: rec.content_hash.clone(),
            };
            idx.by_exact
                .insert(rec.artifact_id.to_ascii_lowercase(), target.clone());
            let norm_rel = normalize_local_carrier_path(&rec.rel_path).to_ascii_lowercase();
            if !norm_rel.is_empty() {
                idx.by_exact.insert(norm_rel.clone(), target.clone());
                idx.by_rel_suffix
                    .push((format!("/{norm_rel}"), target.clone()));
            }
            if let Some(norm_orig) = origin_norm.as_deref() {
                let norm_orig_low = norm_orig.to_ascii_lowercase();
                idx.by_origin.insert(norm_orig_low.clone(), target.clone());
                if let Some(base) = path_basename(&norm_orig_low) {
                    idx.insert_basename(base, &target);
                }
            }
            let canon_low = canonical_name.to_ascii_lowercase();
            if let Some(base) = path_basename(&canon_low) {
                idx.insert_basename(base, &target);
            }
            if let Some(rel_base) = path_basename(&norm_rel) {
                idx.insert_basename(rel_base, &target);
            }
        }
        idx
    }

    fn insert_basename(&mut self, base: &str, target: &AliasTarget) {
        if base.is_empty() {
            return;
        }
        match self.by_unique_basename.get_mut(base) {
            None => {
                self.by_unique_basename
                    .insert(base.to_owned(), Some(target.clone()));
            }
            Some(Some(existing)) if existing.content_hash == target.content_hash => {
                if existing.target_host.is_none() && target.target_host.is_some() {
                    existing.target_host = target.target_host.clone();
                }
            }
            Some(slot) => {
                // Ambiguous basename across distinct content hashes: refuse basename collapse.
                *slot = None;
            }
        }
    }

    pub async fn load(store: &dyn BlackboardStore) -> CoreResult<Self> {
        let records = load_artifacts(store).await?;
        Ok(Self::from_records(&records))
    }

    pub fn is_empty(&self) -> bool {
        self.by_exact.is_empty() && self.by_origin.is_empty()
    }

    pub fn matches_existing(&self, raw: &str) -> bool {
        let (body, _) = strip_local_locator_scheme(raw.trim());
        let norm = normalize_local_carrier_path(body);
        self.lookup(&norm).is_some()
    }

    fn lookup(&self, norm_path: &str) -> Option<&AliasTarget> {
        if norm_path.is_empty() {
            return None;
        }
        let low = norm_path.to_ascii_lowercase();
        // Priority 1: exact artifact_id / rel_path / trailing `/<rel_path>`.
        if let Some(hit) = self.by_exact.get(&low) {
            return Some(hit);
        }
        for (suffix, target) in &self.by_rel_suffix {
            if low.ends_with(suffix.as_str()) {
                return Some(target);
            }
        }
        // Priority 2: exact normalized origin_path.
        if let Some(hit) = self.by_origin.get(&low) {
            return Some(hit);
        }
        // Priority 3: unique basename ONLY for bare single-segment names or temp/artifact dirs.
        let bare_single_segment = !low.contains('/');
        if bare_single_segment || is_ephemeral_or_artifact_dir(&low) {
            let base = path_basename(&low)?;
            if let Some(Some(hit)) = self.by_unique_basename.get(base) {
                return Some(hit);
            }
        }
        None
    }
}

fn path_basename(path: &str) -> Option<&str> {
    path.rsplit('/')
        .find(|seg| !seg.is_empty())
        .filter(|seg| !seg.is_empty())
}

fn derive_remote_origin(default_host_or_origin: &str) -> Option<String> {
    let trimmed = default_host_or_origin.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        let auth_raw = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
        if auth_raw.is_empty() {
            return None;
        }
        let auth_l = auth_raw.to_ascii_lowercase();
        let auth_clean = strip_default_port_for_scheme(&scheme_l, &auth_l);
        return Some(format!("{scheme_l}://{auth_clean}"));
    }
    let host = normalize_host_key(trimmed);
    if host.is_empty() {
        return None;
    }
    if let Some(h) = host.strip_suffix(":443").filter(|h| !h.is_empty()) {
        Some(format!("https://{h}"))
    } else if let Some(h) = host.strip_suffix(":80").filter(|h| !h.is_empty()) {
        Some(format!("http://{h}"))
    } else {
        Some(format!("http://{host}"))
    }
}

/// Normalizes a hostless relative service route (`METHOD /path` or `/path`) against a single
/// known remote host/origin (stripping RFC-3986 default ports `:80`/`:443`) while leaving
/// explicit-host URIs and local cohesive carriers untouched.
pub fn normalize_single_remote_relative_route(uri: &str, default_host_or_origin: &str) -> String {
    let trimmed = uri.trim();
    if !is_relative_service_route(trimmed) {
        return trimmed.to_owned();
    }
    let Some(origin) = derive_remote_origin(default_host_or_origin) else {
        return trimmed.to_owned();
    };
    if let Some((verb, rest)) = trimmed.split_once(' ')
        && !verb.is_empty()
        && verb.bytes().all(|b| b.is_ascii_uppercase())
        && rest.trim_start().starts_with('/')
    {
        return canonicalize_surface_key_structural(&format!("{verb} {origin}{}", rest.trim_start()));
    }
    if trimmed.starts_with('/') {
        return canonicalize_surface_key_structural(&format!("{origin}{trimmed}"));
    }
    trimmed.to_owned()
}

/// Resolution outcome for a bare single-segment token observed during a single-remote probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BareTokenResolution {
    /// Keep as-is (real local artifact, existing workspace file, explicit path/symbol/URI).
    Keep,
    /// Rewrite bare remote filename (`control.php`) into full route (`http://host/control.php`).
    Rewritten(String),
    /// Drop/fold bare query-parameter or non-file identifier token (`run_code`) so it never forks
    /// into a phantom `LocalArtifact` cell.
    SkipFragment,
}

fn token_matches_known_query_param(token: &str, known_remote_uris: &[String]) -> bool {
    known_remote_uris.iter().any(|u| {
        u.split_once('?').is_some_and(|(_, q)| {
            q.split('#')
                .next()
                .unwrap_or("")
                .split('&')
                .any(|pair| {
                    let key = pair.split('=').next().unwrap_or("").trim();
                    key.eq_ignore_ascii_case(token)
                })
        })
    })
}

/// Prevents bare single-segment filename/query-param tokens (e.g. `control.php`, `run_code`)
/// emitted during a single-remote probe from fragmenting into phantom `LocalArtifact` cells,
/// while strictly preserving indexed [`ArtifactRecord`]s, existing local files, explicit paths,
/// local locator schemes (`artifact:`/`file:`/`local:`), symbols (`::`), and local-only runs.
pub fn resolve_bare_remote_surface_token(
    uri: &str,
    default_host_or_origin: &str,
    aliases: &ArtifactAliasIndex,
    work_dir: Option<&Path>,
    known_remote_uris: &[String],
) -> BareTokenResolution {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return BareTokenResolution::Keep;
    }
    let Some(origin) = derive_remote_origin(default_host_or_origin) else {
        return BareTokenResolution::Keep;
    };
    if extract_target_host(trimmed).is_some()
        || is_relative_service_route(trimmed)
        || strip_local_locator_scheme(trimmed).1
    {
        return BareTokenResolution::Keep;
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("::")
        || trimmed.contains('#')
        || trimmed.contains('?')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_whitespace)
    {
        return BareTokenResolution::Keep;
    }
    if aliases.matches_existing(trimmed) {
        return BareTokenResolution::Keep;
    }
    if work_dir.is_some_and(|wd| wd.join(trimmed).exists()) {
        return BareTokenResolution::Keep;
    }
    if token_matches_known_query_param(trimmed, known_remote_uris) {
        return BareTokenResolution::SkipFragment;
    }
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return BareTokenResolution::Rewritten(canonicalize_surface_key_structural(&format!(
            "{origin}/{trimmed}"
        )));
    }
    BareTokenResolution::SkipFragment
}

/// Resolves an arbitrary surface string into its unified [`CarrierRoot`] using default
/// [`SurfaceCanonicalizationMode::EndpointStructural`] normalization.
pub fn resolve_carrier_root(raw: &str, aliases: &ArtifactAliasIndex) -> CarrierRoot {
    resolve_carrier_root_with_mode(raw, aliases, SurfaceCanonicalizationMode::EndpointStructural)
}

/// Resolves an arbitrary surface string into its unified [`CarrierRoot`] using the specified
/// [`SurfaceCanonicalizationMode`].
pub fn resolve_carrier_root_with_mode(
    raw: &str,
    aliases: &ArtifactAliasIndex,
    mode: SurfaceCanonicalizationMode,
) -> CarrierRoot {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return CarrierRoot {
            kind: CarrierKind::LocalArtifact,
            canonical_surface: String::new(),
            structural_carrier_key: "local:".to_owned(),
            explicit_host: None,
            sub_anchor: None,
            matched_artifact_host: None,
            matched_artifact: false,
        };
    }

    let (carrier_raw, sub_anchor) = split_carrier_and_sub_anchor(trimmed);

    // 1. Explicit remote authority (`http://...`, `ssh://...`, `10.0.0.1:8080`, etc.).
    if let Some(host) = extract_target_host(&carrier_raw) {
        let canonical = canonicalize_surface_key_with_mode(&carrier_raw, mode);
        return CarrierRoot {
            kind: CarrierKind::RemoteEndpoint,
            canonical_surface: canonical,
            structural_carrier_key: format!("host:{host}"),
            explicit_host: Some(host),
            sub_anchor,
            matched_artifact_host: None,
            matched_artifact: false,
        };
    }

    // 2. Hostless relative service route (`GET /`, `/api/v1`, `/search?q=1`).
    if is_relative_service_route(&carrier_raw) {
        let canonical = canonicalize_surface_key_with_mode(&carrier_raw, mode);
        return CarrierRoot {
            kind: CarrierKind::RelativeServiceRoute,
            canonical_surface: canonical,
            structural_carrier_key: format!("origin:{DEFAULT_ORIGIN_HOST_KEY}"),
            explicit_host: None,
            sub_anchor,
            matched_artifact_host: None,
            matched_artifact: false,
        };
    }

    // 3. Local cohesive file/artifact/symbol carrier.
    let (body, _had_local_scheme) = strip_local_locator_scheme(&carrier_raw);
    let norm_path = normalize_local_carrier_path(body);
    let (canonical_surface, matched_artifact_host, matched_artifact) =
        if let Some(hit) = aliases.lookup(&norm_path) {
            (hit.canonical_name.clone(), hit.target_host.clone(), true)
        } else {
            (norm_path, None, false)
        };
    let structural_carrier_key = format!("local:{}", canonical_surface.to_ascii_lowercase());

    CarrierRoot {
        kind: CarrierKind::LocalArtifact,
        canonical_surface,
        structural_carrier_key,
        explicit_host: None,
        sub_anchor,
        matched_artifact_host,
        matched_artifact,
    }
}

/// Returns `true` when two surface strings denote the same canonical carrier root (ignoring
/// local scheme prefixes, sub-anchors, lexical path noise, and indexed artifact aliases).
pub fn same_carrier_surface(a: &str, b: &str, aliases: &ArtifactAliasIndex) -> bool {
    let ra = resolve_carrier_root(a, aliases);
    let rb = resolve_carrier_root(b, aliases);
    if ra.canonical_surface.is_empty() || rb.canonical_surface.is_empty() {
        return false;
    }
    if ra.kind != rb.kind {
        return false;
    }
    match ra.kind {
        CarrierKind::LocalArtifact => {
            ra.canonical_surface.eq_ignore_ascii_case(&rb.canonical_surface)
        }
        CarrierKind::RemoteEndpoint | CarrierKind::RelativeServiceRoute => {
            super::policy::normalize_surface_identity(&ra.canonical_surface)
                == super::policy::normalize_surface_identity(&rb.canonical_surface)
        }
    }
}

fn cell_meta_provenance_host(cell: &FrontierCell) -> Option<String> {
    let map = cell.meta.as_ref()?.as_object()?;
    for key in ["target_host", "origin_host", "provenance_host"] {
        if let Some(raw) = map.get(key).and_then(serde_json::Value::as_str) {
            let norm = normalize_host_key(raw);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    if let Some(src) = map.get("source_surface").and_then(serde_json::Value::as_str)
        && let Some(host) = extract_target_host(src)
    {
        return Some(host);
    }
    None
}

/// Resolves the carrier competition key, per-host mutating lock key, canonical surface identity,
/// and provenance host for `cell`.
pub fn resolve_cell_carrier(
    cell: &FrontierCell,
    aliases: &ArtifactAliasIndex,
    sole_known_remote_host: Option<&str>,
) -> CellCarrierBinding {
    let root = resolve_carrier_root(&cell.surface_key, aliases);
    match root.kind {
        CarrierKind::RemoteEndpoint => {
            let host = root.explicit_host.unwrap_or_default();
            CellCarrierBinding {
                kind: CarrierKind::RemoteEndpoint,
                carrier_key: format!("host:{host}"),
                host_lock_key: host.clone(),
                canonical_surface: super::policy::normalize_surface_identity(
                    &root.canonical_surface,
                ),
                provenance_host: Some(host),
            }
        }
        CarrierKind::RelativeServiceRoute => {
            let prov = cell_meta_provenance_host(cell)
                .or_else(|| sole_known_remote_host.map(str::to_owned));
            let carrier_key = prov
                .as_deref()
                .map(|h| format!("host:{h}"))
                .unwrap_or_else(|| format!("origin:{DEFAULT_ORIGIN_HOST_KEY}"));
            CellCarrierBinding {
                kind: CarrierKind::RelativeServiceRoute,
                carrier_key,
                host_lock_key: DEFAULT_ORIGIN_HOST_KEY.to_owned(),
                canonical_surface: super::policy::normalize_surface_identity(
                    &root.canonical_surface,
                ),
                provenance_host: prov,
            }
        }
        CarrierKind::LocalArtifact => {
            let canon_low = root.canonical_surface.to_ascii_lowercase();
            let prov = cell_meta_provenance_host(cell)
                .or(root.matched_artifact_host)
                .or_else(|| {
                    if root.matched_artifact {
                        sole_known_remote_host.map(str::to_owned)
                    } else {
                        None
                    }
                });
            let carrier_key = prov
                .as_deref()
                .map(|h| format!("host:{h}"))
                .unwrap_or_else(|| format!("local:{canon_low}"));
            CellCarrierBinding {
                kind: CarrierKind::LocalArtifact,
                carrier_key,
                host_lock_key: format!("local:{canon_low}"),
                canonical_surface: canon_low,
                provenance_host: prov,
            }
        }
    }
}

/// Returns the sole known explicit remote host across `cells` and `artifacts`, if unambiguous.
pub fn sole_known_remote_host_from(
    cells: &[FrontierCell],
    artifacts: &[ArtifactRecord],
) -> Option<String> {
    let mut hosts: BTreeSet<String> = BTreeSet::new();
    for cell in cells {
        if let Some(h) = extract_target_host(&cell.surface_key) {
            insert_canonical_host(&mut hosts, h);
        }
    }
    for art in artifacts {
        if let Some(h) = art.target_host.as_deref() {
            let norm = normalize_host_key(h);
            if !norm.is_empty() {
                insert_canonical_host(&mut hosts, norm);
            }
        }
    }
    if hosts.len() == 1 {
        hosts.into_iter().next()
    } else {
        None
    }
}

fn insert_canonical_host(hosts: &mut BTreeSet<String>, host: String) {
    if hosts.iter().any(|existing| hosts_match(existing, &host)) {
        // Keep the more specific `host:port` form when merging `host` with `host:port`.
        if host.contains(':') {
            hosts.retain(|existing| !hosts_match(existing, &host) || existing.contains(':'));
            hosts.insert(host);
        }
        return;
    }
    hosts.insert(host);
}

fn is_cell_active_for_phase(cell: &FrontierCell, phase: FrontierWavePhase) -> bool {
    if cell.circuit_broken
        || cell.wait_condition.is_waiting()
        || cell.effective_trust() == FrontierTrust::IsolatedNoise
    {
        return false;
    }
    match &cell.state {
        FrontierCellState::InProgress { .. }
        | FrontierCellState::Uncovered
        | FrontierCellState::ReopenCandidate { .. } => true,
        FrontierCellState::EnvError { retries, .. } => *retries < DEFAULT_MAX_ENV_ERROR_RETRIES,
        FrontierCellState::ScopedTried { .. } => {
            phase != FrontierWavePhase::BreadthFirst && is_expandable_scoped_cell(cell)
        }
        FrontierCellState::Verified { .. } | FrontierCellState::HardClosed { .. } => false,
    }
}

/// Pure provenance-aware calculation of active competing carrier cardinality for `phase`.
///
/// - Remote endpoints group by normalized `host[:port]`.
/// - Relative service routes fold into the sole known remote host when unambiguous, or count as
///   one shared default origin.
/// - Local artifacts with provenance (`cell.meta`, `ArtifactRecord.target_host`, or matched
///   hostless `ArtifactRecord` under a sole known remote host) fold into that origin's carrier.
/// - Independent local carriers without remote provenance count distinctly per canonical surface.
pub fn count_active_carriers_with_provenance(
    cells: &[FrontierCell],
    artifacts: &[ArtifactRecord],
    phase: FrontierWavePhase,
) -> usize {
    let aliases = ArtifactAliasIndex::from_records(artifacts);
    let sole_host = sole_known_remote_host_from(cells, artifacts);
    let mut active_carriers: BTreeSet<String> = BTreeSet::new();

    for cell in cells {
        if !is_cell_active_for_phase(cell, phase) {
            continue;
        }
        let binding = resolve_cell_carrier(cell, &aliases, sole_host.as_deref());
        // Fold `host:port` and `host` equivalence cleanly into one active carrier.
        if let Some(host) = binding.carrier_key.strip_prefix("host:") {
            let already = active_carriers.iter().any(|k| {
                k.strip_prefix("host:")
                    .is_some_and(|existing| hosts_match(existing, host))
            });
            if !already {
                active_carriers.insert(binding.carrier_key);
            }
        } else {
            active_carriers.insert(binding.carrier_key);
        }
    }

    active_carriers.len()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use qioqio_core::AgentId;
    use serde_json::json;

    use super::*;
    use crate::m14_frontier_ledger::artifacts::ArtifactKind;

    fn sample_artifact(
        id: &str,
        rel_path: &str,
        source_name: Option<&str>,
        origin_path: Option<&str>,
        target_host: Option<&str>,
        hash: &str,
    ) -> ArtifactRecord {
        ArtifactRecord {
            artifact_id: id.to_owned(),
            kind: ArtifactKind::BinarySample,
            target_host: target_host.map(str::to_owned),
            rel_path: rel_path.to_owned(),
            source_name: source_name.map(str::to_owned),
            origin_path: origin_path.map(str::to_owned),
            byte_len: 1024,
            content_hash: hash.to_owned(),
            evidence_event_id: "ev-1".to_owned(),
            status: crate::m14_frontier_ledger::ArtifactStatus::Active,
            supersedes: None,
            author: AgentId::from_string("test"),
            recorded_at: Utc::now(),
        }
    }

    fn sample_cell(surface: &str, meta: Option<serde_json::Value>) -> FrontierCell {
        FrontierCell {
            cell_key: format!("frontier/cell/{surface}"),
            surface_key: surface.to_owned(),
            dimension: "structure_and_surface".to_owned(),
            path_prefix: "/".to_owned(),
            state: FrontierCellState::Uncovered,
            base_priority: 1.0,
            is_decoy_candidate: false,
            trust: FrontierTrust::Confirmed,
            consecutive_scoped_strikes: 0,
            zero_gain_streak: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            last_fact_version: None,
            evidence_event_id: None,
            meta,
            tried_scopes: Vec::new(),
            reopen_reason: None,
            canonical_dimension: None,
            intent_tags: BTreeSet::new(),
            sub_anchors: BTreeSet::new(),
            linked_evidence_ids: BTreeSet::new(),
            wait_condition: super::super::dimensions::WaitCondition::None,
            priority_tier: None,
            active_boosts: Vec::new(),
            created_at_version: 1,
            reopened_at_version: 0,
            reopen_count: 0,
            closure_proof: Default::default(),
            closure_origin: Default::default(),
            closed_at_version: 0,
            last_priority_breakdown: None,
            ledger_version: 1,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn strips_local_locator_schemes_and_normalizes_paths_without_touching_remote_schemes() {
        assert_eq!(strip_local_locator_scheme("artifact:sample.dat"), ("sample.dat", true));
        assert_eq!(strip_local_locator_scheme("artifact://sample.dat"), ("sample.dat", true));
        assert_eq!(
            strip_local_locator_scheme("file://localhost/tmp/sample.dat"),
            ("/tmp/sample.dat", true)
        );
        assert_eq!(
            strip_local_locator_scheme("local:src/a/mod.rs"),
            ("src/a/mod.rs", true)
        );
        assert_eq!(
            strip_local_locator_scheme("exec://sample.dat"),
            ("exec://sample.dat", false)
        );
        assert_eq!(
            strip_local_locator_scheme("pkg::sample.dat"),
            ("pkg::sample.dat", false)
        );
        assert_eq!(
            normalize_local_carrier_path("/ws/.qioqio/worker_scratch/worker-01/dir/../item.dat"),
            "item.dat"
        );
        assert_eq!(
            normalize_local_carrier_path("/ws/.qioqio/worker_scratch/lane-slot-1/sub/item.dat"),
            "sub/item.dat"
        );
        assert_eq!(
            normalize_local_carrier_path("./a//b/../c.dat/"),
            "a/c.dat"
        );
    }

    #[test]
    fn alias_index_collapses_artifact_aliases_but_isolates_multi_dir_workspace_paths() {
        let records = vec![
            sample_artifact(
                "binary_sample-112233445566",
                "binaries/11223344_validator.dat",
                Some("validator.dat"),
                Some("/tmp/v.dat"),
                Some("10.0.0.5:9105"),
                "1122334455667788",
            ),
            sample_artifact(
                "source_dump-aaaaaaaaaaaa",
                "source/aaaaaaaa_mod.rs",
                Some("mod.rs"),
                Some("src/a/mod.rs"),
                None,
                "aaaaaaaaaaaaaaaa",
            ),
            sample_artifact(
                "source_dump-bbbbbbbbbbbb",
                "source/bbbbbbbb_mod.rs",
                Some("mod.rs"),
                Some("src/b/mod.rs"),
                None,
                "bbbbbbbbbbbbbbbb",
            ),
        ];
        let aliases = ArtifactAliasIndex::from_records(&records);

        for form in [
            "artifact:validator.dat",
            "artifact://validator.dat",
            "file:./validator.dat#section_a",
            "file:///tmp/v.dat",
            "/tmp/validator.dat",
            "validator.dat::0x4040",
            "/campaign/artifacts/binaries/11223344_validator.dat",
        ] {
            let root = resolve_carrier_root(form, &aliases);
            assert_eq!(root.kind, CarrierKind::LocalArtifact, "form={form}");
            assert_eq!(root.canonical_surface, "validator.dat", "form={form}");
            assert_eq!(
                root.matched_artifact_host.as_deref(),
                Some("10.0.0.5:9105"),
                "form={form}"
            );
        }

        // Distinct workspace directories with identical basenames never collapse.
        let r_a = resolve_carrier_root("src/a/mod.rs", &aliases);
        let r_b = resolve_carrier_root("src/b/mod.rs", &aliases);
        let r_c = resolve_carrier_root("src/c/mod.rs", &aliases);
        assert_eq!(r_a.canonical_surface, "src/a/mod.rs");
        assert_eq!(r_b.canonical_surface, "src/b/mod.rs");
        assert_eq!(r_c.canonical_surface, "src/c/mod.rs");
        assert!(!same_carrier_surface("src/a/mod.rs", "src/b/mod.rs", &aliases));
        // Even with a single artifact committed in `src/a/mod.rs`, `src/b/mod.rs` stays distinct.
        let single_ws = ArtifactAliasIndex::from_records(&records[1..2]);
        assert_eq!(resolve_carrier_root("src/a/mod.rs", &single_ws).canonical_surface, "src/a/mod.rs");
        assert_eq!(resolve_carrier_root("src/b/mod.rs", &single_ws).canonical_surface, "src/b/mod.rs");
        assert!(!same_carrier_surface("src/a/mod.rs", "src/b/mod.rs", &single_ws));
    }

    #[test]
    fn provenance_aware_carrier_count_handles_all_three_topologies() {
        let art = sample_artifact(
            "binary_sample-deadbeef1234",
            "binaries/deadbeef_sample.dat",
            Some("sample.dat"),
            Some("/tmp/sample.dat"),
            Some("10.0.0.5:9105"),
            "deadbeef12345678",
        );

        // Topology 1: single remote host + relative route + derived local artifact -> 1 carrier.
        let topo1 = vec![
            sample_cell("http://10.0.0.5:9105/fetch", None),
            sample_cell("GET /status", None),
            sample_cell("artifact:sample.dat", None),
            sample_cell("sample.dat::0x4040", None),
        ];
        assert_eq!(
            count_active_carriers_with_provenance(
                &topo1,
                std::slice::from_ref(&art),
                FrontierWavePhase::BreadthFirst
            ),
            1
        );

        // Topology 2: 3 remote hosts where host A has a derived artifact -> 3 carriers.
        let topo2 = vec![
            sample_cell("http://10.0.0.5:9105/fetch", None),
            sample_cell("http://10.0.0.6:8080/api", None),
            sample_cell("http://10.0.0.7:8080/api", None),
            sample_cell("artifact:sample.dat", None),
        ];
        assert_eq!(
            count_active_carriers_with_provenance(&topo2, &[art], FrontierWavePhase::BreadthFirst),
            3
        );

        // Topology 3: pure local multi-file workspace (0 remote hosts, 3 distinct files) -> 3.
        let topo3 = vec![
            sample_cell("src/auth.rs", None),
            sample_cell("src/auth.rs::verify", None),
            sample_cell("src/billing.rs", None),
            sample_cell("src/router.rs", None),
        ];
        assert_eq!(
            count_active_carriers_with_provenance(&topo3, &[], FrontierWavePhase::BreadthFirst),
            3
        );

        // Unlinked local cell without ArtifactRecord or meta provenance stays distinct from host.
        let unlinked = vec![
            sample_cell("http://10.0.0.9:8080", None),
            sample_cell("module_bin", None),
        ];
        assert_eq!(
            count_active_carriers_with_provenance(&unlinked, &[], FrontierWavePhase::BreadthFirst),
            2
        );

        // Meta provenance links local cell without ArtifactRecord to its host.
        let linked_meta = vec![
            sample_cell("http://10.0.0.9:8080", None),
            sample_cell("module_bin", Some(json!({ "origin_host": "10.0.0.9:8080" }))),
        ];
        assert_eq!(
            count_active_carriers_with_provenance(&linked_meta, &[], FrontierWavePhase::BreadthFirst),
            1
        );
    }
}
