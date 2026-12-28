use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AssetError, AssetResult};

/// Default maximum managed blob size (128 MiB).
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 128 * 1024 * 1024;

/// 3-layer Asset Space scope hierarchy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetScope {
    Global,
    Project,
    Session,
}

impl AssetScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Session => "session",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "global" => Ok(Self::Global),
            "project" => Ok(Self::Project),
            "session" => Ok(Self::Session),
            other => Err(AssetError::Validation(format!(
                "unknown asset scope '{other}' (expected global, project, or session)"
            ))),
        }
    }

    pub fn can_promote_to(self, target: Self) -> bool {
        matches!(
            (self, target),
            (Self::Session, Self::Project)
                | (Self::Session, Self::Global)
                | (Self::Project, Self::Global)
        )
    }
}

impl std::fmt::Display for AssetScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AssetScope {
    type Err = AssetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_strict(s)
    }
}

/// Resolved directory layout for the 3-layer Asset Space (`Global`, `Project`, `Session`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSpacePaths {
    pub global_dir: PathBuf,
    pub project_dir: Option<PathBuf>,
    pub session_dir: Option<PathBuf>,
}

impl AssetSpacePaths {
    /// Resolves `Global`, `Project`, and `Session` store directories from process environment
    /// and optional explicit workspace/project/session hints.
    pub fn resolve(
        project_root: Option<&Path>,
        project_id: Option<&str>,
        session_dir: Option<&Path>,
    ) -> AssetResult<Self> {
        Self::resolve_with(
            project_root,
            project_id,
            session_dir,
            std::env::var_os("QIOQIO_ASSETS_GLOBAL_DIR").as_deref(),
            std::env::var_os("QIOQIO_ASSETS_PROJECT_DIR").as_deref(),
            std::env::var_os("QIOQIO_ASSET_SESSION_DIR").as_deref(),
            std::env::var_os("QIOQIO_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
            std::env::var_os("USERPROFILE").as_deref(),
        )
    }

    /// Deterministic environment-injected path resolution (suitable for isolated tests).
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_with(
        project_root: Option<&Path>,
        project_id: Option<&str>,
        session_dir: Option<&Path>,
        assets_global_env: Option<&OsStr>,
        assets_project_env: Option<&OsStr>,
        asset_session_env: Option<&OsStr>,
        qioqio_home_env: Option<&OsStr>,
        home_env: Option<&OsStr>,
        userprofile_env: Option<&OsStr>,
    ) -> AssetResult<Self> {
        let qioqio_home = resolve_qioqio_home_with(qioqio_home_env, home_env, userprofile_env);

        let global_dir = non_empty_env_path(assets_global_env)
            .unwrap_or_else(|| qioqio_home.join("assets"));

        let project_dir = if let Some(env_dir) = non_empty_env_path(assets_project_env) {
            Some(env_dir)
        } else {
            let trimmed_id = project_id.map(str::trim).filter(|s| !s.is_empty());
            if let Some(pid) = trimmed_id {
                validate_project_id(pid)?;
            }
            match (project_root, trimmed_id) {
                (Some(root), _) => Some(root.join(".qioqio").join("assets")),
                (None, Some(pid)) => Some(qioqio_home.join("projects").join(pid).join("assets")),
                (None, None) => None,
            }
        };

        let resolved_session = if let Some(env_dir) = non_empty_env_path(asset_session_env) {
            Some(env_dir)
        } else {
            session_dir
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join("assets"))
        };

        Ok(Self {
            global_dir,
            project_dir,
            session_dir: resolved_session,
        })
    }

    pub fn dir_for(&self, scope: AssetScope) -> Option<&Path> {
        match scope {
            AssetScope::Global => Some(self.global_dir.as_path()),
            AssetScope::Project => self.project_dir.as_deref(),
            AssetScope::Session => self.session_dir.as_deref(),
        }
    }

    pub fn db_path(store_root: &Path) -> PathBuf {
        store_root.join("assets.db")
    }

    pub fn blobs_dir(store_root: &Path) -> PathBuf {
        store_root.join("blobs")
    }
}

fn validate_project_id(project_id: &str) -> AssetResult<()> {
    if project_id.contains('\0')
        || project_id.contains('/')
        || project_id.contains('\\')
        || project_id == "."
        || project_id == ".."
        || project_id.contains("..")
    {
        return Err(AssetError::InvalidPath(format!(
            "invalid project_id '{project_id}': path separators and traversal segments are forbidden"
        )));
    }
    Ok(())
}

fn resolve_qioqio_home_with(
    qioqio_home_env: Option<&OsStr>,
    home_env: Option<&OsStr>,
    userprofile_env: Option<&OsStr>,
) -> PathBuf {
    if let Some(path) = non_empty_env_path(qioqio_home_env) {
        return path;
    }
    if let Some(home) = non_empty_env_path(home_env) {
        return home.join(".qioqio");
    }
    if let Some(up) = non_empty_env_path(userprofile_env) {
        return up.join(".qioqio");
    }
    PathBuf::from(".qioqio")
}

fn non_empty_env_path(val: Option<&OsStr>) -> Option<PathBuf> {
    let os = val?;
    if os.is_empty() {
        return None;
    }
    if let Some(s) = os.to_str()
        && s.trim().is_empty()
    {
        return None;
    }
    Some(PathBuf::from(os))
}

/// Domain-agnostic asset category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    File,
    Image,
    Document,
    Snippet,
    Note,
    Entity,
}

impl AssetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Image => "image",
            Self::Document => "document",
            Self::Snippet => "snippet",
            Self::Note => "note",
            Self::Entity => "entity",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "file" => Ok(Self::File),
            "image" => Ok(Self::Image),
            "document" => Ok(Self::Document),
            "snippet" => Ok(Self::Snippet),
            "note" => Ok(Self::Note),
            "entity" => Ok(Self::Entity),
            other => Err(AssetError::Validation(format!(
                "unknown asset kind '{other}' (expected file, image, document, snippet, note, or entity)"
            ))),
        }
    }
}

impl std::fmt::Display for AssetKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AssetKind {
    type Err = AssetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_strict(s)
    }
}

/// Storage backing strategy for an asset payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    ManagedBlob,
    ExternalRef,
    Inline,
}

impl StorageMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ManagedBlob => "managed_blob",
            Self::ExternalRef => "external_ref",
            Self::Inline => "inline",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "managed_blob" => Ok(Self::ManagedBlob),
            "external_ref" => Ok(Self::ExternalRef),
            "inline" => Ok(Self::Inline),
            other => Err(AssetError::Validation(format!(
                "unknown storage_mode '{other}' (expected managed_blob, external_ref, or inline)"
            ))),
        }
    }
}

impl std::fmt::Display for StorageMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StorageMode {
    type Err = AssetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_strict(s)
    }
}

/// Asset sensitivity ceiling controlling promotion and Fact Cloud export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    #[default]
    Normal,
    Secret,
}

impl Sensitivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Secret => "secret",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "normal" => Ok(Self::Normal),
            "secret" => Ok(Self::Secret),
            other => Err(AssetError::Validation(format!(
                "unknown sensitivity '{other}' (expected normal or secret)"
            ))),
        }
    }
}

impl std::fmt::Display for Sensitivity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Sensitivity {
    type Err = AssetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_strict(s)
    }
}

/// Directed link verification/coverage state.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    #[default]
    Discovered,
    Untested,
    Verified,
    Failed,
    Obsolete,
}

impl LinkState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Untested => "untested",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Obsolete => "obsolete",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "discovered" => Ok(Self::Discovered),
            "untested" => Ok(Self::Untested),
            "verified" => Ok(Self::Verified),
            "failed" => Ok(Self::Failed),
            "obsolete" => Ok(Self::Obsolete),
            other => Err(AssetError::Validation(format!(
                "unknown link_state '{other}' (expected discovered, untested, verified, failed, or obsolete)"
            ))),
        }
    }
}

impl std::fmt::Display for LinkState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LinkState {
    type Err = AssetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_strict(s)
    }
}

/// Canonical asset metadata record stored in `assets`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetRecord {
    #[serde(default)]
    pub seq: i64,
    pub id: String,
    pub scope: AssetScope,
    pub kind: AssetKind,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub storage_mode: StorageMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub attrs_json: BTreeMap<String, Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_asset_status")]
    pub status: String,
    #[serde(default)]
    pub sensitivity: Sensitivity,
    pub created_at: String,
    pub updated_at: String,
}

fn default_asset_status() -> String {
    "active".to_owned()
}

impl AssetRecord {
    /// Resolves the local filesystem path for `ManagedBlob` (`<store_root>/blobs/<aa>/<sha256>`)
    /// or `ExternalRef` (`external_path`). Returns `None` for `Inline` or incomplete pointers.
    pub fn resolved_local_path(&self, store_root: &Path) -> Option<PathBuf> {
        match self.storage_mode {
            StorageMode::ManagedBlob => {
                let hex = self.blob_sha256.as_deref()?.trim();
                if hex.len() < 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                let lower = hex.to_ascii_lowercase();
                let prefix = &lower[..2];
                Some(store_root.join("blobs").join(prefix).join(lower))
            }
            StorageMode::ExternalRef => self
                .external_path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            StorageMode::Inline => None,
        }
    }
}

/// Directed relationship edge between two assets in `asset_links`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetLink {
    pub id: String,
    pub src_id: String,
    pub rel: String,
    pub dst_id: String,
    #[serde(default)]
    pub state: LinkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_asset_id: Option<String>,
    #[serde(default)]
    pub note: String,
    pub updated_at: String,
}

/// Detailed view of a single asset with inbound/outbound links and resolved local path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetDetail {
    pub asset: AssetRecord,
    pub outbound_links: Vec<AssetLink>,
    pub inbound_links: Vec<AssetLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_local_path: Option<PathBuf>,
}

/// Decoupled Fact Cloud export payload produced only for `Sensitivity::Normal` assets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactCloudExportRecord {
    pub asset_id: String,
    pub scope: AssetScope,
    pub kind: AssetKind,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_local_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub size_bytes: u64,
    #[serde(default)]
    pub attrs_json: BTreeMap<String, Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Store-level safety and capacity configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetStoreConfig {
    pub max_blob_bytes: u64,
    pub allowed_external_roots: Option<Vec<PathBuf>>,
}

impl Default for AssetStoreConfig {
    fn default() -> Self {
        Self {
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            allowed_external_roots: None,
        }
    }
}

/// Input payload for creating a new asset in `AssetStore::put`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAssetInput {
    pub kind: AssetKind,
    pub title: String,
    pub summary: String,
    pub storage_mode: StorageMode,
    pub source_bytes: Option<Vec<u8>>,
    pub source_path: Option<PathBuf>,
    pub external_path: Option<PathBuf>,
    pub inline_text: Option<String>,
    pub mime_type: Option<String>,
    pub attrs_json: BTreeMap<String, Value>,
    pub tags: Vec<String>,
    pub status: Option<String>,
    pub sensitivity: Sensitivity,
}

impl NewAssetInput {
    pub fn inline(kind: AssetKind, title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            summary: String::new(),
            storage_mode: StorageMode::Inline,
            source_bytes: None,
            source_path: None,
            external_path: None,
            inline_text: Some(text.into()),
            mime_type: Some("text/plain".to_owned()),
            attrs_json: BTreeMap::new(),
            tags: Vec::new(),
            status: None,
            sensitivity: Sensitivity::Normal,
        }
    }

    pub fn managed_blob_bytes(
        kind: AssetKind,
        title: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            summary: String::new(),
            storage_mode: StorageMode::ManagedBlob,
            source_bytes: Some(bytes),
            source_path: None,
            external_path: None,
            inline_text: None,
            mime_type: None,
            attrs_json: BTreeMap::new(),
            tags: Vec::new(),
            status: None,
            sensitivity: Sensitivity::Normal,
        }
    }

    pub fn managed_blob_file(
        kind: AssetKind,
        title: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            summary: String::new(),
            storage_mode: StorageMode::ManagedBlob,
            source_bytes: None,
            source_path: Some(path.into()),
            external_path: None,
            inline_text: None,
            mime_type: None,
            attrs_json: BTreeMap::new(),
            tags: Vec::new(),
            status: None,
            sensitivity: Sensitivity::Normal,
        }
    }

    pub fn external_ref(
        kind: AssetKind,
        title: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            summary: String::new(),
            storage_mode: StorageMode::ExternalRef,
            source_bytes: None,
            source_path: None,
            external_path: Some(path.into()),
            inline_text: None,
            mime_type: None,
            attrs_json: BTreeMap::new(),
            tags: Vec::new(),
            status: None,
            sensitivity: Sensitivity::Normal,
        }
    }
}

/// Partial update payload for `AssetStore::update`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateAssetInput {
    pub id: String,
    pub kind: Option<AssetKind>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub inline_text: Option<Option<String>>,
    pub mime_type: Option<Option<String>>,
    pub attrs_json: Option<BTreeMap<String, Value>>,
    pub tags: Option<Vec<String>>,
    pub status: Option<String>,
    pub sensitivity: Option<Sensitivity>,
}

/// Deterministic deduplication policy for `AssetStore::upsert`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum UpsertMatchPolicy {
    /// Match existing asset by `(kind, lower(title))`.
    #[default]
    ByKindAndTitle,
    /// Match existing asset by `(kind, attrs_json[key])` (falling back to `(kind, title)` when absent).
    ByKindAndAttr { key: String },
}

/// Outcome of an idempotent `AssetStore::upsert` operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertResult {
    pub record: AssetRecord,
    pub created: bool,
}

/// Sort ordering for paginated asset queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetSortOrder {
    #[default]
    UpdatedDesc,
    TitleAsc,
    SizeDesc,
    KindAsc,
}

impl AssetSortOrder {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpdatedDesc => "updated_desc",
            Self::TitleAsc => "title_asc",
            Self::SizeDesc => "size_desc",
            Self::KindAsc => "kind_asc",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "updated" | "updated_desc" | "recent" => Ok(Self::UpdatedDesc),
            "title" | "title_asc" | "name" => Ok(Self::TitleAsc),
            "size" | "size_desc" => Ok(Self::SizeDesc),
            "kind" | "kind_asc" => Ok(Self::KindAsc),
            other => Err(AssetError::Validation(format!(
                "unknown sort order '{other}' (expected updated_desc, title_asc, size_desc, or kind_asc)"
            ))),
        }
    }
}

impl std::fmt::Display for AssetSortOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Upsert payload for `AssetStore::link`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkAssetInput {
    pub src_id: String,
    pub rel: String,
    pub dst_id: String,
    pub state: LinkState,
    pub evidence_asset_id: Option<String>,
    pub note: String,
}

/// Query parameters for FTS5 + structured facet search.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub kind: Option<AssetKind>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub exclude_status: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub attr_filters: BTreeMap<String, String>,
    #[serde(default)]
    pub sensitivity: Option<Sensitivity>,
    #[serde(default)]
    pub sort: AssetSortOrder,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: usize,
}

/// Dynamic facet counts discovered from a scope store (tags, entity subtypes, and common attr keys).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetScopeFacets {
    pub total_assets: usize,
    pub kind_counts: BTreeMap<AssetKind, usize>,
    pub tag_counts: BTreeMap<String, usize>,
    pub entity_subtype_counts: BTreeMap<String, usize>,
    pub top_attr_keys: Vec<String>,
}

/// Paginated search/browse result paired with total matching count.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPageResult {
    pub items: Vec<AssetRecord>,
    pub total_count: usize,
    pub top_attr_keys: Vec<String>,
}

/// Search hit pairing an `AssetRecord` with an optional BM25 rank score.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssetSearchHit {
    pub asset: AssetRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bm25_rank: Option<f64>,
}

/// Query parameters for directed link coverage matrix queries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMatrixQuery {
    #[serde(default)]
    pub src_kind: Option<AssetKind>,
    #[serde(default)]
    pub dst_kind: Option<AssetKind>,
    #[serde(default)]
    pub rel: Option<String>,
    #[serde(default)]
    pub state: Option<LinkState>,
    #[serde(default)]
    pub include_unlinked_pairs: bool,
}

/// Single joined row in an `AssetMatrixResult`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMatrixRow {
    pub src_id: String,
    pub src_title: String,
    pub src_kind: AssetKind,
    pub rel: String,
    pub dst_id: String,
    pub dst_title: String,
    pub dst_kind: AssetKind,
    pub state: LinkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_asset_id: Option<String>,
    pub note: String,
    pub updated_at: String,
}

/// Unlinked `(src, dst)` candidate pair when `include_unlinked_pairs = true`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMatrixMissingPair {
    pub src_id: String,
    pub src_title: String,
    pub src_kind: AssetKind,
    pub rel: String,
    pub dst_id: String,
    pub dst_title: String,
    pub dst_kind: AssetKind,
}

/// Per-state counts across matched matrix links.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMatrixSummary {
    pub discovered: usize,
    pub untested: usize,
    pub verified: usize,
    pub failed: usize,
    pub obsolete: usize,
    pub total_links: usize,
}

/// Complete coverage matrix output including rows, summary counts, and optional unlinked pairs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMatrixResult {
    pub rows: Vec<AssetMatrixRow>,
    pub summary: AssetMatrixSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_pairs: Vec<AssetMatrixMissingPair>,
}

/// Traversal direction for multi-hop graph and shortest-path queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetGraphDirection {
    Outbound,
    Inbound,
    #[default]
    Both,
}

impl AssetGraphDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outbound => "outbound",
            Self::Inbound => "inbound",
            Self::Both => "both",
        }
    }

    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "outbound" | "out" => Ok(Self::Outbound),
            "inbound" | "in" => Ok(Self::Inbound),
            "both" | "any" => Ok(Self::Both),
            other => Err(AssetError::Validation(format!(
                "invalid graph direction '{other}': expected one of outbound, inbound, both"
            ))),
        }
    }
}

impl std::fmt::Display for AssetGraphDirection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Query parameters for bounded multi-hop subgraph or whole-store graph snapshots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetGraphQuery {
    #[serde(default)]
    pub root_id: Option<String>,
    #[serde(default)]
    pub direction: AssetGraphDirection,
    #[serde(default = "default_graph_max_depth")]
    pub max_depth: usize,
    #[serde(default = "default_graph_max_nodes")]
    pub max_nodes: usize,
    #[serde(default)]
    pub kind: Option<AssetKind>,
    #[serde(default)]
    pub rel: Option<String>,
    #[serde(default)]
    pub states: Vec<LinkState>,
    #[serde(default)]
    pub exclude_states: Vec<LinkState>,
}

const fn default_graph_max_depth() -> usize {
    3
}

const fn default_graph_max_nodes() -> usize {
    64
}

impl Default for AssetGraphQuery {
    fn default() -> Self {
        Self {
            root_id: None,
            direction: AssetGraphDirection::Both,
            max_depth: default_graph_max_depth(),
            max_nodes: default_graph_max_nodes(),
            kind: None,
            rel: None,
            states: Vec::new(),
            exclude_states: Vec::new(),
        }
    }
}

/// Compact node representation inside a graph or shortest-path result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetGraphNode {
    pub id: String,
    pub title: String,
    pub kind: AssetKind,
    pub status: String,
    pub sensitivity: Sensitivity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub depth: usize,
    pub in_degree: usize,
    pub out_degree: usize,
}

/// Bounded directed-graph snapshot returned by `AssetStore::graph`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetGraphResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
    pub nodes: Vec<AssetGraphNode>,
    pub edges: Vec<AssetLink>,
    pub truncated: bool,
    pub summary: AssetMatrixSummary,
}

/// Query parameters for deterministic BFS shortest-path traversal between two assets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPathQuery {
    pub src_id: String,
    pub dst_id: String,
    #[serde(default = "default_path_direction")]
    pub direction: AssetGraphDirection,
    #[serde(default = "default_path_max_depth")]
    pub max_depth: usize,
    #[serde(default)]
    pub rels: Vec<String>,
    #[serde(default)]
    pub states: Vec<LinkState>,
    #[serde(default)]
    pub exclude_states: Vec<LinkState>,
}

const fn default_path_direction() -> AssetGraphDirection {
    AssetGraphDirection::Outbound
}

const fn default_path_max_depth() -> usize {
    6
}

impl AssetPathQuery {
    pub fn new(src_id: impl Into<String>, dst_id: impl Into<String>) -> Self {
        Self {
            src_id: src_id.into(),
            dst_id: dst_id.into(),
            direction: default_path_direction(),
            max_depth: default_path_max_depth(),
            rels: Vec::new(),
            states: Vec::new(),
            exclude_states: Vec::new(),
        }
    }
}

/// Deterministic shortest-path output returned by `AssetStore::shortest_path`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPathResult {
    pub found: bool,
    pub src_id: String,
    pub dst_id: String,
    pub hop_count: usize,
    pub nodes: Vec<AssetGraphNode>,
    pub steps: Vec<AssetLink>,
}
