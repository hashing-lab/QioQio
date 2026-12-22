//! `M16` (`m16_asset_space`): thin hot-pluggable adapter mounting the 100% domain-agnostic
//! `qioqio-assets` 3-layer Asset Space (`Global` / `Project` / `Session`) into `qioqio-harness`.
//!
//! - Exposes 2 lean flat-schema tools: `asset_write` (`put | update | link | promote | delete`)
//!   and `asset_search` (`query | get | links | matrix`) with progressive disclosure.
//! - Resolves scope directories dynamically per tool call from `ToolContext::env` FIRST
//!   (`QIOQIO_ASSET_SESSION_DIR`, `QIOQIO_ASSETS_PROJECT_DIR`, `QIOQIO_ASSETS_GLOBAL_DIR`), then
//!   `AssetSpaceConfig`, then `ctx.workspace_root` / `$QIOQIO_HOME`, caching `AssetStore` instances
//!   by canonicalized directory `PathBuf` so concurrent subagents stay cleanly isolated.
//! - Enforces `untrusted_repo` containment checks and the hard Rust `Sensitivity::Secret`
//!   promotion/export boundary before touching destination stores or `FactStore`.

pub mod tools;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_assets::{AssetScope, AssetSpacePaths, AssetStore, AssetStoreConfig, DEFAULT_MAX_BLOB_BYTES};
use qioqio_core::{
    AgentStartContext, CoreResult, Durability, HarnessPlugin, HookDecision, PluginContext,
    PluginMetadata, Tool,
};
use serde::{Deserialize, Serialize};

use crate::m10_safety_guard::{Redactor, canonicalize_with_nonexistent_tail};

pub const PLUGIN_ID: &str = "m16_asset_space";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSpaceConfig {
    pub global_dir: Option<PathBuf>,
    pub project_dir: Option<PathBuf>,
    pub session_dir: Option<PathBuf>,
    pub facts_dir: Option<PathBuf>,
    pub inject_session_hint: bool,
    pub max_hint_chars: usize,
    pub allow_agent_writes: bool,
    pub untrusted_repo: bool,
    pub max_blob_bytes: u64,
    pub allowed_external_roots: Option<Vec<PathBuf>>,
}

impl Default for AssetSpaceConfig {
    fn default() -> Self {
        Self {
            global_dir: None,
            project_dir: None,
            session_dir: None,
            facts_dir: None,
            inject_session_hint: true,
            max_hint_chars: 1200,
            allow_agent_writes: true,
            untrusted_repo: false,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            allowed_external_roots: None,
        }
    }
}

pub struct AssetSpacePlugin {
    metadata: PluginMetadata,
    config: AssetSpaceConfig,
    stores: Arc<StdMutex<BTreeMap<(PathBuf, AssetScope), AssetStore>>>,
    redactor: Arc<Redactor>,
}

impl AssetSpacePlugin {
    pub fn new(config: AssetSpaceConfig) -> Self {
        Self {
            metadata: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "Scoped Asset Space".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                durability: Durability::Capability,
                description: "Domain-agnostic 3-layer (Global/Project/Session) local Asset Space backed by SQLite WAL + Contentless FTS5, SHA-256 blobs, directed AssetLink coverage matrices, and secret promotion gates.".to_owned(),
            },
            config,
            stores: Arc::new(StdMutex::new(BTreeMap::new())),
            redactor: Arc::new(Redactor::new(&[])),
        }
    }

    pub fn with_redactor(mut self, redactor: Arc<Redactor>) -> Self {
        self.redactor = redactor;
        self
    }

    pub fn config(&self) -> &AssetSpaceConfig {
        &self.config
    }

    pub(crate) fn shared_handle(&self) -> tools::AssetToolShared {
        tools::AssetToolShared {
            config: self.config.clone(),
            stores: Arc::clone(&self.stores),
            redactor: Arc::clone(&self.redactor),
        }
    }
}

pub(crate) fn canonicalize_store_key(path: &Path) -> Result<PathBuf, String> {
    canonicalize_with_nonexistent_tail(path)
        .map_err(|e| format!("invalid asset space path '{}': {e}", path.display()))
}

pub(crate) fn is_nested_inside(candidate: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let norm_root = canonicalize_with_nonexistent_tail(root).unwrap_or_else(|_| root.to_path_buf());
    let Ok(norm_cand) = canonicalize_with_nonexistent_tail(candidate) else {
        return true;
    };
    norm_cand == norm_root || norm_cand.starts_with(&norm_root)
}

pub(crate) fn check_untrusted_containment(
    untrusted_repo: bool,
    candidate: &Path,
    workspace_root: &Path,
    work_dir: &Path,
) -> Result<(), String> {
    if untrusted_repo
        && (is_nested_inside(candidate, workspace_root) || is_nested_inside(candidate, work_dir))
    {
        return Err(format!(
            "blocked: Asset Space path '{}' lies inside untrusted workspace",
            candidate.display()
        ));
    }
    Ok(())
}

pub(crate) fn resolve_scope_dir(
    config: &AssetSpaceConfig,
    scope: AssetScope,
    ctx_env: &BTreeMap<String, String>,
    workspace_root: &Path,
) -> Option<PathBuf> {
    let raw = match scope {
        AssetScope::Session => non_empty_ctx_env_path(ctx_env, "QIOQIO_ASSET_SESSION_DIR")
            .or_else(|| config.session_dir.clone())
            .or_else(|| non_empty_proc_env_path("QIOQIO_ASSET_SESSION_DIR")),
        AssetScope::Project => non_empty_ctx_env_path(ctx_env, "QIOQIO_ASSETS_PROJECT_DIR")
            .or_else(|| config.project_dir.clone())
            .or_else(|| non_empty_proc_env_path("QIOQIO_ASSETS_PROJECT_DIR"))
            .or_else(|| {
                (!config.untrusted_repo && !workspace_root.as_os_str().is_empty())
                    .then(|| workspace_root.join(".qioqio").join("assets"))
            }),
        AssetScope::Global => non_empty_ctx_env_path(ctx_env, "QIOQIO_ASSETS_GLOBAL_DIR")
            .or_else(|| config.global_dir.clone())
            .or_else(|| non_empty_proc_env_path("QIOQIO_ASSETS_GLOBAL_DIR"))
            .or_else(|| Some(resolve_qioqio_home(ctx_env).join("assets"))),
    }?;
    if raw.is_relative() && !workspace_root.as_os_str().is_empty() {
        Some(workspace_root.join(raw))
    } else {
        Some(raw)
    }
}

pub(crate) fn resolve_facts_dir(
    config: &AssetSpaceConfig,
    ctx_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    non_empty_ctx_env_path(ctx_env, "QIOQIO_FACTS_DIR")
        .or_else(|| config.facts_dir.clone())
        .or_else(|| non_empty_proc_env_path("QIOQIO_FACTS_DIR"))
        .or_else(|| Some(resolve_qioqio_home(ctx_env).join("facts")))
}

pub(crate) fn open_or_get_cached_store(
    stores: &StdMutex<BTreeMap<(PathBuf, AssetScope), AssetStore>>,
    dir: &Path,
    scope: AssetScope,
    store_config: &AssetStoreConfig,
    create_if_missing: bool,
) -> Result<Option<AssetStore>, String> {
    let key_path = canonicalize_store_key(dir)?;
    let cache_key = (key_path.clone(), scope);
    {
        let guard = stores
            .lock()
            .map_err(|_| "asset store cache mutex poisoned".to_owned())?;
        if let Some(existing) = guard.get(&cache_key) {
            return Ok(Some(existing.clone()));
        }
    }

    if !create_if_missing && !AssetSpacePaths::db_path(&key_path).is_file() {
        return Ok(None);
    }

    let opened = AssetStore::open_with_config(&key_path, scope, store_config.clone())
        .map_err(|e| e.to_string())?;
    let canon_path = std::fs::canonicalize(&key_path).unwrap_or(key_path);

    let mut guard = stores
        .lock()
        .map_err(|_| "asset store cache mutex poisoned".to_owned())?;
    let store = guard.entry((canon_path, scope)).or_insert(opened).clone();
    Ok(Some(store))
}

fn non_empty_ctx_env_path(ctx_env: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    ctx_env
        .get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn non_empty_proc_env_path(key: &str) -> Option<PathBuf> {
    let val = std::env::var_os(key)?;
    if val.is_empty() {
        return None;
    }
    if let Some(s) = val.to_str()
        && s.trim().is_empty()
    {
        return None;
    }
    Some(PathBuf::from(val))
}

fn resolve_qioqio_home(ctx_env: &BTreeMap<String, String>) -> PathBuf {
    if let Some(p) = non_empty_ctx_env_path(ctx_env, "QIOQIO_HOME")
        .or_else(|| non_empty_proc_env_path("QIOQIO_HOME"))
    {
        return p;
    }
    if let Some(home) =
        non_empty_ctx_env_path(ctx_env, "HOME").or_else(|| non_empty_proc_env_path("HOME"))
    {
        return home.join(".qioqio");
    }
    if let Some(up) = non_empty_ctx_env_path(ctx_env, "USERPROFILE")
        .or_else(|| non_empty_proc_env_path("USERPROFILE"))
    {
        return up.join(".qioqio");
    }
    PathBuf::from(".qioqio")
}

#[async_trait]
impl HarnessPlugin for AssetSpacePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.metadata
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let shared = self.shared_handle();
        let mut out: Vec<Arc<dyn Tool>> = Vec::new();
        if self.config.allow_agent_writes {
            out.push(Arc::new(tools::AssetWriteTool::new(shared.clone())));
        }
        out.push(Arc::new(tools::AssetSearchTool::new(shared)));
        out
    }

    async fn before_agent(
        &self,
        _ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if !self.config.inject_session_hint || self.config.max_hint_chars == 0 {
            return Ok(HookDecision::Continue);
        }

        // Keep `static_system_prefix` 100% static and deterministic so concurrent subagents
        // sharing a `PrefixStabilityGuard` never drift or mutate prefix hashes.
        let hint = "\n\n[AssetSpace M16] 3-layer scoped Asset Space (`session`, `project`, `global`). Use `asset_write` (`put|update|link|unlink|promote|delete`) to index discovered entities, files, images, documents, snippets, notes, and directed `AssetLink` relations as multi-step work progresses; use `asset_search` (`query|get|links|matrix|graph|path`) for progressive disclosure, uncovered pair matrices, multi-hop subgraphs, and BFS shortest paths (inspect large payloads with `read`). `sensitivity=\"secret\"` assets stay strictly confined to `session` scope and cannot be promoted.";
        let clipped: String = hint.chars().take(self.config.max_hint_chars).collect();
        start.static_system_prefix.push_str(&clipped);
        Ok(HookDecision::Continue)
    }
}
