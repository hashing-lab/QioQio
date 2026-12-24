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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_assets::{
    AssetMatrixQuery, AssetScope, AssetSpacePaths, AssetStore, AssetStoreConfig,
    DEFAULT_MAX_BLOB_BYTES, Sensitivity,
};
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, ChatMessage, CoreResult, Durability, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionId, Tool,
};
use serde::{Deserialize, Serialize};

use crate::m10_safety_guard::{Redactor, canonicalize_with_nonexistent_tail};
use crate::state_bridge::{DigestAnchorProvider, MAX_DIGEST_ANCHOR_CHARS, clip_digest_anchor};

pub const PLUGIN_ID: &str = "m16_asset_space";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSpaceConfig {
    pub global_dir: Option<PathBuf>,
    pub project_dir: Option<PathBuf>,
    pub session_dir: Option<PathBuf>,
    pub facts_dir: Option<PathBuf>,
    pub facts_write_vault: String,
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
            facts_write_vault: "global".to_owned(),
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
    session_envs: Arc<StdMutex<BTreeMap<SessionId, BTreeMap<String, String>>>>,
    catalog_pending: Arc<StdMutex<BTreeSet<SessionId>>>,
    redactor: Arc<Redactor>,
}

const TRACKED_SESSION_ENV_KEYS: &[&str] = &[
    "QIOQIO_ASSET_SESSION_DIR",
    "QIOQIO_ASSETS_PROJECT_DIR",
    "QIOQIO_ASSETS_GLOBAL_DIR",
    "QIOQIO_FACTS_DIR",
    "QIOQIO_HOME",
    "HOME",
    "USERPROFILE",
];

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
            session_envs: Arc::new(StdMutex::new(BTreeMap::new())),
            catalog_pending: Arc::new(StdMutex::new(BTreeSet::new())),
            redactor: Arc::new(Redactor::new(&[])),
        }
    }

    fn record_session_env(&self, session_id: &SessionId, env: &BTreeMap<String, String>) {
        let filtered: BTreeMap<String, String> = TRACKED_SESSION_ENV_KEYS
            .iter()
            .filter_map(|&k| {
                env.get(k)
                    .map(|v| v.trim())
                    .filter(|v| !v.is_empty())
                    .map(|v| (k.to_owned(), v.to_owned()))
            })
            .collect();
        if let Ok(mut guard) = self.session_envs.lock() {
            if filtered.is_empty() {
                guard.remove(session_id);
            } else {
                guard.insert(session_id.clone(), filtered);
            }
        }
    }

    fn clear_session_env(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.session_envs.lock() {
            guard.remove(session_id);
        }
    }

    fn arm_catalog_pending(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.catalog_pending.lock() {
            guard.insert(session_id.clone());
        }
    }

    fn take_catalog_pending(&self, session_id: &SessionId) -> bool {
        self.catalog_pending
            .lock()
            .ok()
            .is_some_and(|mut guard| guard.remove(session_id))
    }

    fn clear_catalog_pending(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.catalog_pending.lock() {
            guard.remove(session_id);
        }
    }

    fn session_env_for(&self, session_id: &SessionId) -> BTreeMap<String, String> {
        self.session_envs
            .lock()
            .ok()
            .and_then(|g| g.get(session_id).cloned())
            .unwrap_or_default()
    }

    fn store_config(&self) -> AssetStoreConfig {
        AssetStoreConfig {
            max_blob_bytes: self.config.max_blob_bytes,
            allowed_external_roots: self.config.allowed_external_roots.clone(),
        }
    }

    fn open_existing_scope_store(
        &self,
        scope: AssetScope,
        ctx_env: &BTreeMap<String, String>,
        workspace_root: &Path,
        work_dir: &Path,
    ) -> Option<AssetStore> {
        let dir = resolve_scope_dir(&self.config, scope, ctx_env, workspace_root)?;
        check_untrusted_containment(self.config.untrusted_repo, &dir, workspace_root, work_dir)
            .ok()?;
        open_or_get_cached_store(&self.stores, &dir, scope, &self.store_config(), false)
            .ok()
            .flatten()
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
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.record_session_env(&ctx.session_id, &start.env);
        if !self.config.inject_session_hint || self.config.max_hint_chars == 0 {
            self.clear_catalog_pending(&ctx.session_id);
            return Ok(HookDecision::Continue);
        }
        self.arm_catalog_pending(&ctx.session_id);

        // Keep `static_system_prefix` 100% static and deterministic so concurrent subagents
        // sharing a `PrefixStabilityGuard` never drift or mutate prefix hashes.
        let hint = "\n\n[AssetSpace M16] 3-layer scoped Asset Space (`session`, `project`, `global`). Use `asset_write` (`put|update|link|unlink|promote|delete`) to index discovered entities, files, images, documents, snippets, notes, and directed `AssetLink` relations as multi-step work progresses; use `asset_search` (`query|get|links|matrix|graph|path`) for progressive disclosure, uncovered pair matrices, multi-hop subgraphs, and BFS shortest paths (inspect large payloads with `read`). `sensitivity=\"secret\"` assets stay strictly confined to `session` scope and cannot be promoted.";
        let clipped: String = hint.chars().take(self.config.max_hint_chars).collect();
        start.static_system_prefix.push_str(&clipped);
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if !self.config.inject_session_hint
            || self.config.max_hint_chars == 0
            || !self.take_catalog_pending(&ctx.session_id)
        {
            return Ok(HookDecision::Continue);
        }

        let ctx_env = self.session_env_for(&ctx.session_id);
        let mut scope_parts = Vec::new();
        let mut first_scope: Option<&'static str> = None;
        for scope in [AssetScope::Session, AssetScope::Project, AssetScope::Global] {
            let Some(store) =
                self.open_existing_scope_store(scope, &ctx_env, &ctx.workspace_root, &ctx.work_dir)
            else {
                continue;
            };
            let Ok(assets) = store.list(None, None, 200) else {
                continue;
            };
            if assets.is_empty() {
                continue;
            }
            if first_scope.is_none() {
                first_scope = Some(scope.as_str());
            }
            let matrix_summary = store
                .matrix(&AssetMatrixQuery {
                    include_unlinked_pairs: false,
                    ..AssetMatrixQuery::default()
                })
                .ok()
                .map(|m| m.summary);
            let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
            for a in &assets {
                *by_kind.entry(a.kind.as_str()).or_insert(0) += 1;
            }
            let kinds_str = by_kind
                .into_iter()
                .map(|(k, c)| format!("{c} {k}"))
                .collect::<Vec<_>>()
                .join(", ");
            let links_str = match matrix_summary {
                Some(s) if s.total_links > 0 => {
                    let pending = s.discovered + s.untested;
                    format!(
                        ", {} links ({} verified, {} pending, {} failed)",
                        s.total_links, s.verified, pending, s.failed
                    )
                }
                _ => String::new(),
            };
            let count_str = if assets.len() == 200 {
                "200+".to_owned()
            } else {
                assets.len().to_string()
            };
            scope_parts.push(format!(
                "{}: {count_str} assets ({kinds_str}){links_str}",
                scope.as_str()
            ));
        }

        if !scope_parts.is_empty() {
            let hint_scope = first_scope.unwrap_or("session");
            let msg = format!(
                "[AssetSpace M16 Catalog] {}. Use `asset_search(mode=\"graph\"|\"matrix\"|\"path\", scope=\"{hint_scope}\")` to inspect existing topology and uncovered pairs before re-probing.",
                scope_parts.join("; ")
            );
            let clipped: String = msg.chars().take(self.config.max_hint_chars).collect();
            model_ctx
                .messages
                .push(ChatMessage::plugin_context(PLUGIN_ID, clipped));
        }
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.clear_session_env(&ctx.session_id);
        self.clear_catalog_pending(&ctx.session_id);
        Ok(())
    }
}

#[async_trait]
impl DigestAnchorProvider for AssetSpacePlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn render_digest_anchor(&self, ctx: &PluginContext) -> CoreResult<Option<String>> {
        if !self.config.inject_session_hint || self.config.max_hint_chars == 0 {
            return Ok(None);
        }
        let ctx_env = self.session_env_for(&ctx.session_id);
        let Some(store) = self.open_existing_scope_store(
            AssetScope::Session,
            &ctx_env,
            &ctx.workspace_root,
            &ctx.work_dir,
        ) else {
            return Ok(None);
        };
        let Ok(assets) = store.list(None, None, 32) else {
            return Ok(None);
        };
        if assets.is_empty() {
            return Ok(None);
        }
        let matrix = store
            .matrix(&AssetMatrixQuery {
                include_unlinked_pairs: false,
                ..AssetMatrixQuery::default()
            })
            .ok();

        let known_sensitivity: BTreeMap<&str, Sensitivity> = assets
            .iter()
            .map(|a| (a.id.as_str(), a.sensitivity))
            .collect();
        let is_secret = |id: &str| -> bool {
            if let Some(&sens) = known_sensitivity.get(id) {
                return sens == Sensitivity::Secret;
            }
            store
                .get(id)
                .ok()
                .is_some_and(|rec| rec.sensitivity == Sensitivity::Secret)
        };

        let count_str = if assets.len() == 32 {
            "32+".to_owned()
        } else {
            assets.len().to_string()
        };
        let mut out = String::new();
        if let Some(ref m) = matrix {
            let pending = m.summary.discovered + m.summary.untested;
            let _ = writeln!(
                out,
                "[AssetSpace M16 Session Anchor] {count_str} assets, {} links ({} verified, {} pending, {} failed)",
                m.summary.total_links,
                m.summary.verified,
                pending,
                m.summary.failed
            );
        } else {
            let _ = writeln!(out, "[AssetSpace M16 Session Anchor] {count_str} assets");
        }

        out.push_str("Nodes:");
        for a in assets.iter().take(8) {
            let id_short: String = a.id.chars().take(8).collect();
            let (title_clean, sec_tag): (String, &str) = if a.sensitivity == Sensitivity::Secret {
                ("[redacted-secret]".to_owned(), " [secret]")
            } else {
                (a.title.chars().take(48).collect(), "")
            };
            let _ = write!(
                out,
                "\n- {id_short} ({}, {}): {title_clean}{sec_tag}",
                a.kind.as_str(),
                a.status
            );
        }

        if let Some(ref m) = matrix
            && !m.rows.is_empty()
        {
            out.push_str("\nLinks:");
            for row in m.rows.iter().take(8) {
                let src_t: String = if is_secret(&row.src_id) {
                    "[redacted-secret]".to_owned()
                } else {
                    row.src_title.chars().take(32).collect()
                };
                let dst_t: String = if is_secret(&row.dst_id) {
                    "[redacted-secret]".to_owned()
                } else {
                    row.dst_title.chars().take(32).collect()
                };
                let _ = write!(
                    out,
                    "\n- {src_t} --({}, {})--> {dst_t}",
                    row.rel,
                    row.state.as_str()
                );
            }
        }
        out.push_str(
            "\nCall `asset_search(mode=\"graph\"|\"matrix\"|\"path\", scope=\"session\")` for full topology.",
        );
        let redacted = self.redactor.redact_str(&out).await;
        Ok(Some(clip_digest_anchor(&redacted, MAX_DIGEST_ANCHOR_CHARS)))
    }
}
