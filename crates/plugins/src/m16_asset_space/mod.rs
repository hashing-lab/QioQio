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
    AssetKind, AssetMatrixQuery, AssetScope, AssetSpacePaths, AssetStore, AssetStoreConfig,
    DEFAULT_MAX_BLOB_BYTES, NewAssetInput, Sensitivity, UpdateAssetInput,
};
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, ChatMessage, CoreError, CoreResult, Durability,
    HarnessPlugin, HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionId, Tool,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::m10_safety_guard::{Redactor, canonicalize_with_nonexistent_tail};
use crate::semantic_sieve::{SemanticSieveHandle, clip_text_chars};
use crate::state_bridge::{
    AssetSyncProvider, BridgeAssetInput, BridgeAssetSyncReport, DigestAnchorProvider,
    MAX_DIGEST_ANCHOR_CHARS, clip_digest_anchor,
};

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
    sieve: Option<SemanticSieveHandle>,
    sieve_asset_select: bool,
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
            sieve: None,
            sieve_asset_select: false,
        }
    }

    /// Attaches an optional auxiliary-LLM `SemanticSieve` handle to rank non-secret session
    /// assets for relevance when rendering post-compaction working-memory anchors.
    pub fn with_semantic_sieve(
        mut self,
        handle: SemanticSieveHandle,
        asset_select: bool,
    ) -> Self {
        self.sieve = Some(handle);
        self.sieve_asset_select = asset_select;
        self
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
        let ctx_env = self.session_env_for(&ctx.session_id);
        if let Some(session_dir) =
            resolve_scope_dir(&self.config, AssetScope::Session, &ctx_env, &ctx.workspace_root)
            && let Ok(key_path) = canonicalize_store_key(&session_dir)
            && let Ok(mut guard) = self.stores.lock()
        {
            guard.remove(&(key_path, AssetScope::Session));
        }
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
        self.render_session_anchor_inner(ctx, MAX_DIGEST_ANCHOR_CHARS)
            .await
    }
}

impl AssetSpacePlugin {
    async fn render_session_anchor_inner(
        &self,
        ctx: &PluginContext,
        max_chars: usize,
    ) -> CoreResult<Option<String>> {
        if max_chars == 0 {
            return Ok(None);
        }
        let mut ctx_env = self.session_env_for(&ctx.session_id);
        if !ctx_env.contains_key("QIOQIO_ASSET_SESSION_DIR")
            && let Some(sdir) = ctx
                .metadata
                .get("asset_session_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            ctx_env.insert("QIOQIO_ASSET_SESSION_DIR".to_owned(), sdir.to_owned());
        }
        let Some(store) = self.open_existing_scope_store(
            AssetScope::Session,
            &ctx_env,
            &ctx.workspace_root,
            &ctx.work_dir,
        ) else {
            return Ok(None);
        };
        let Ok(mut assets) = store.list(None, None, 64) else {
            return Ok(None);
        };
        if assets.is_empty() {
            return Ok(None);
        }
        // Prioritize agent-authored assets (notes/artifacts/snippets without `bridge_kind`)
        // over auto-bridged surface entities so high-signal records are never crowded out
        // of the post-compaction anchor.
        assets.sort_by(|a, b| {
            let rank = |r: &qioqio_assets::AssetRecord| -> u8 {
                let is_bridged = r.attrs_json.contains_key("bridge_kind");
                match (is_bridged, r.kind) {
                    (false, AssetKind::Note | AssetKind::Document | AssetKind::Snippet | AssetKind::File) => 0,
                    (false, _) => 1,
                    (true, AssetKind::Note | AssetKind::Document | AssetKind::Snippet | AssetKind::File) => 2,
                    (true, _) => 3,
                }
            };
            rank(a).cmp(&rank(b)).then_with(|| b.seq.cmp(&a.seq))
        });

        // Optional SemanticSieve reranking during compaction: promotes the 1–6 most relevant
        // non-secret session assets for the current task without ever rewriting fields or
        // exposing `Sensitivity::Secret` records to the auxiliary model.
        if self.sieve_asset_select
            && let Some(sieve) = self.sieve.as_ref()
        {
            let non_secret_count = assets
                .iter()
                .filter(|a| a.sensitivity != Sensitivity::Secret)
                .count();
            if non_secret_count > 4 {
                self.rerank_assets_with_sieve(ctx, sieve, &mut assets).await;
            }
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

        let count_str = if assets.len() == 64 {
            "64+".to_owned()
        } else {
            assets.len().to_string()
        };
        let footer = "\nCall `asset_search(mode=\"graph\"|\"matrix\"|\"path\", scope=\"session\")` for full topology, or `asset_search(mode=\"get\", id=\"<id>\")` for full note details.";
        let footer_chars = footer.chars().count();
        let body_budget = max_chars.saturating_sub(footer_chars);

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
            let line = if a.sensitivity == Sensitivity::Secret {
                format!(
                    "\n- {id_short} ({}, {}): [redacted-secret] [secret]",
                    a.kind.as_str(),
                    a.status
                )
            } else {
                let title_clean: String = a.title.chars().take(60).collect();
                let summary_clean = a.summary.split_whitespace().collect::<Vec<_>>().join(" ");
                if !summary_clean.is_empty() && !summary_clean.eq_ignore_ascii_case(&title_clean) {
                    let sum_clip: String = summary_clean.chars().take(64).collect();
                    format!(
                        "\n- {id_short} ({}, {}): {title_clean} — {sum_clip}",
                        a.kind.as_str(),
                        a.status
                    )
                } else {
                    format!(
                        "\n- {id_short} ({}, {}): {title_clean}",
                        a.kind.as_str(),
                        a.status
                    )
                }
            };
            if out.chars().count().saturating_add(line.chars().count()) > body_budget {
                break;
            }
            out.push_str(&line);
        }

        if let Some(ref m) = matrix
            && !m.rows.is_empty()
        {
            let header = "\nLinks:";
            if out.chars().count().saturating_add(header.chars().count()) <= body_budget {
                let mut links_buf = String::new();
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
                    let line = format!(
                        "\n- {src_t} --({}, {})--> {dst_t}",
                        row.rel,
                        row.state.as_str()
                    );
                    if out
                        .chars()
                        .count()
                        .saturating_add(header.chars().count())
                        .saturating_add(links_buf.chars().count())
                        .saturating_add(line.chars().count())
                        > body_budget
                    {
                        break;
                    }
                    links_buf.push_str(&line);
                }
                if !links_buf.is_empty() {
                    out.push_str(header);
                    out.push_str(&links_buf);
                }
            }
        }
        if max_chars > footer_chars {
            out.push_str(footer);
        }
        let redacted = self.redactor.redact_str(&out).await;
        Ok(Some(clip_digest_anchor(&redacted, max_chars)))
    }

    async fn rerank_assets_with_sieve(
        &self,
        ctx: &PluginContext,
        sieve: &SemanticSieveHandle,
        assets: &mut Vec<qioqio_assets::AssetRecord>,
    ) {
        let mut recent_ctx = String::new();
        if let Ok(Some(head)) = ctx.event_log.head().await
            && let Ok(events) = ctx.event_log.lineage(&head).await
        {
            if let Some(first_user) = events.iter().find_map(|e| match &e.payload {
                qioqio_core::EventPayload::UserInput { content, .. }
                    if !content.trim().is_empty() =>
                {
                    Some(content.as_str())
                }
                _ => None,
            }) {
                let _ = writeln!(recent_ctx, "Goal: {}", clip_text_chars(first_user, 360));
            }
            let recent_assistant: Vec<&str> = events
                .iter()
                .rev()
                .filter_map(|e| match &e.payload {
                    qioqio_core::EventPayload::ModelResponse { content, .. }
                        if content.trim().len() >= 20 =>
                    {
                        Some(content.as_str())
                    }
                    _ => None,
                })
                .take(2)
                .collect();
            for msg in recent_assistant.into_iter().rev() {
                let _ = writeln!(recent_ctx, "Recent: {}", clip_text_chars(msg, 280));
            }
        }

        let mut prompt = String::new();
        if !recent_ctx.trim().is_empty() {
            prompt.push_str(&recent_ctx);
            prompt.push('\n');
        }
        prompt.push_str("Session assets (select up to 6 most relevant IDs for resuming after compaction):\n");
        let mut eligible = 0usize;
        for a in assets.iter().take(28) {
            if a.sensitivity == Sensitivity::Secret {
                continue;
            }
            let id_short: String = a.id.chars().take(8).collect();
            let title = clip_text_chars(&a.title, 72);
            let sum = clip_text_chars(&a.summary, 90);
            let _ = writeln!(
                prompt,
                "- id={id_short} ({}, {}): {title}{}",
                a.kind.as_str(),
                a.status,
                if sum.is_empty() {
                    String::new()
                } else {
                    format!(" — {sum}")
                }
            );
            eligible += 1;
        }
        if eligible <= 4 {
            return;
        }

        #[derive(Debug, Default, Deserialize)]
        struct SieveSelectedAssets {
            #[serde(default)]
            selected_ids: Vec<String>,
        }
        const SYSTEM: &str = "\
You are a strict working-memory asset selector (`SemanticSieve`). \
Given the current task context and a list of session assets, return the 1 to 6 asset IDs most \
essential to keep visible after context compaction. Never invent IDs. Output valid JSON ONLY:\n\
{\"selected_ids\":[]}";

        let Some(selected) = sieve
            .complete_json::<SieveSelectedAssets>(SYSTEM, &prompt, 192)
            .await
        else {
            return;
        };
        if selected.selected_ids.is_empty() {
            return;
        }

        let mut prioritized_ids: Vec<String> = Vec::new();
        for raw in selected.selected_ids.into_iter().take(6) {
            let needle = raw.trim().to_ascii_lowercase();
            if needle.len() < 6 {
                continue;
            }
            if let Some(found) = assets.iter().find(|a| {
                a.sensitivity != Sensitivity::Secret
                    && (a.id.to_ascii_lowercase() == needle
                        || a.id.to_ascii_lowercase().starts_with(&needle))
            }) && !prioritized_ids.contains(&found.id)
            {
                prioritized_ids.push(found.id.clone());
            }
        }
        if prioritized_ids.is_empty() {
            return;
        }

        let mut reordered = Vec::with_capacity(assets.len());
        let chosen_set: BTreeSet<String> = prioritized_ids.iter().cloned().collect();
        for pid in prioritized_ids {
            if let Some(rec) = assets.iter().find(|a| a.id == pid) {
                reordered.push(rec.clone());
            }
        }
        for rec in assets.iter() {
            if !chosen_set.contains(&rec.id) {
                reordered.push(rec.clone());
            }
        }
        *assets = reordered;
    }
}

fn map_bridge_asset_kind(raw: &str) -> AssetKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "file" => AssetKind::File,
        "image" => AssetKind::Image,
        "document" | "handoff" => AssetKind::Document,
        "snippet" | "evidence" => AssetKind::Snippet,
        "note" | "finding" => AssetKind::Note,
        _ => AssetKind::Entity,
    }
}

fn is_bridge_item_secret(item: &BridgeAssetInput) -> bool {
    item.kind.eq_ignore_ascii_case("secret")
        || item.scope_dims.iter().any(|d| d.eq_ignore_ascii_case("secret"))
}

#[async_trait]
impl AssetSyncProvider for AssetSpacePlugin {
    async fn pull_startup_context(
        &self,
        ctx: &PluginContext,
        max_items: usize,
    ) -> CoreResult<Vec<BridgeAssetInput>> {
        if max_items == 0 {
            return Ok(Vec::new());
        }
        let mut ctx_env = self.session_env_for(&ctx.session_id);
        if !ctx_env.contains_key("QIOQIO_ASSET_SESSION_DIR")
            && let Some(sdir) = ctx
                .metadata
                .get("asset_session_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            ctx_env.insert("QIOQIO_ASSET_SESSION_DIR".to_owned(), sdir.to_owned());
        }

        let mut out = Vec::new();
        for scope in [AssetScope::Session, AssetScope::Project] {
            if out.len() >= max_items {
                break;
            }
            let Some(store) =
                self.open_existing_scope_store(scope, &ctx_env, &ctx.workspace_root, &ctx.work_dir)
            else {
                continue;
            };
            let remaining = max_items.saturating_sub(out.len());
            let Ok(assets) = store.list(None, None, remaining.max(16)) else {
                continue;
            };
            for asset in assets {
                if out.len() >= max_items {
                    break;
                }
                if asset.sensitivity == Sensitivity::Secret {
                    continue;
                }
                let title = self.redactor.redact_str(&asset.title).await;
                let summary = if asset.summary.trim().is_empty() {
                    None
                } else {
                    Some(self.redactor.redact_str(&asset.summary).await)
                };
                let location = match asset
                    .external_path
                    .as_deref()
                    .or_else(|| asset.attrs_json.get("location").and_then(Value::as_str))
                {
                    Some(loc) if !loc.trim().is_empty() => {
                        Some(self.redactor.redact_str(loc).await)
                    }
                    _ => None,
                };
                let vantage = asset
                    .attrs_json
                    .get("vantage")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let kind = asset
                    .attrs_json
                    .get("bridge_kind")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| asset.kind.as_str())
                    .to_owned();
                let scope_dims = asset
                    .attrs_json
                    .get("scope_dims")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| asset.tags.clone());
                let evidence_event_id = asset
                    .attrs_json
                    .get("evidence_event_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let source_unit_id = asset
                    .attrs_json
                    .get("source_unit_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                out.push(BridgeAssetInput {
                    title,
                    kind,
                    status: asset.status,
                    vantage,
                    scope_dims,
                    summary,
                    location,
                    evidence_event_id,
                    source_unit_id,
                });
            }
        }
        Ok(out)
    }

    async fn sync_frontier_assets(
        &self,
        ctx: &PluginContext,
        items: &[BridgeAssetInput],
    ) -> CoreResult<BridgeAssetSyncReport> {
        if items.is_empty() {
            return Ok(BridgeAssetSyncReport::default());
        }
        let mut ctx_env = self.session_env_for(&ctx.session_id);
        if !ctx_env.contains_key("QIOQIO_ASSET_SESSION_DIR")
            && let Some(sdir) = ctx
                .metadata
                .get("asset_session_dir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            ctx_env.insert("QIOQIO_ASSET_SESSION_DIR".to_owned(), sdir.to_owned());
        }

        let Some(dir) = resolve_scope_dir(
            &self.config,
            AssetScope::Session,
            &ctx_env,
            &ctx.workspace_root,
        ) else {
            return Ok(BridgeAssetSyncReport {
                upserted_ids: Vec::new(),
                skipped: items.len(),
            });
        };
        check_untrusted_containment(
            self.config.untrusted_repo,
            &dir,
            &ctx.workspace_root,
            &ctx.work_dir,
        )
        .map_err(CoreError::SafetyViolation)?;

        let store = open_or_get_cached_store(
            &self.stores,
            &dir,
            AssetScope::Session,
            &self.store_config(),
            true,
        )
        .map_err(|e| CoreError::plugin(PLUGIN_ID, e))?
        .ok_or_else(|| CoreError::plugin(PLUGIN_ID, "failed to open session AssetStore"))?;

        let existing = store.list(None, None, 1000).unwrap_or_default();
        let mut existing_by_key: BTreeMap<(String, String, String), String> = BTreeMap::new();
        for rec in existing {
            let v = rec
                .attrs_json
                .get("vantage")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let bkind = rec
                .attrs_json
                .get("bridge_kind")
                .and_then(Value::as_str)
                .unwrap_or_else(|| rec.kind.as_str())
                .trim()
                .to_ascii_lowercase();
            existing_by_key.insert((bkind, rec.title.clone(), v), rec.id);
        }

        let mut report = BridgeAssetSyncReport::default();
        for item in items {
            let raw_title = item.title.trim();
            if raw_title.is_empty() {
                report.skipped += 1;
                continue;
            }
            let title = self.redactor.redact_str(raw_title).await;
            let summary = match item.summary.as_deref() {
                Some(s) if !s.trim().is_empty() => self.redactor.redact_str(s.trim()).await,
                _ => String::new(),
            };
            let location = match item.location.as_deref() {
                Some(loc) if !loc.trim().is_empty() => {
                    Some(self.redactor.redact_str(loc.trim()).await)
                }
                _ => None,
            };
            let vantage = item.vantage.trim().to_ascii_lowercase();
            let bridge_kind = item.kind.trim().to_ascii_lowercase();
            let kind = map_bridge_asset_kind(&bridge_kind);
            let sensitivity = if is_bridge_item_secret(item) {
                Sensitivity::Secret
            } else {
                Sensitivity::Normal
            };
            let status = if item.status.trim().is_empty() {
                "discovered".to_owned()
            } else {
                item.status.trim().to_ascii_lowercase()
            };

            let mut attrs = BTreeMap::new();
            attrs.insert("vantage".to_owned(), json!(vantage));
            attrs.insert("bridge_kind".to_owned(), json!(bridge_kind));
            attrs.insert("scope_dims".to_owned(), json!(item.scope_dims));
            if let Some(ref loc) = location {
                attrs.insert("location".to_owned(), json!(loc));
            }
            if let Some(ref ev) = item.evidence_event_id {
                attrs.insert("evidence_event_id".to_owned(), json!(ev));
            }
            if let Some(ref su) = item.source_unit_id {
                attrs.insert("source_unit_id".to_owned(), json!(su));
            }

            let lookup_key = (bridge_kind.clone(), title.clone(), vantage.clone());
            if let Some(existing_id) = existing_by_key.get(&lookup_key) {
                let res = store.update(UpdateAssetInput {
                    id: existing_id.clone(),
                    kind: None,
                    title: Some(title),
                    summary: Some(summary),
                    inline_text: None,
                    mime_type: None,
                    attrs_json: Some(attrs),
                    tags: Some(item.scope_dims.clone()),
                    status: Some(status),
                    sensitivity: Some(sensitivity),
                });
                match res {
                    Ok(rec) => report.upserted_ids.push(rec.id),
                    Err(_) => report.skipped += 1,
                }
            } else {
                let mut input = NewAssetInput::inline(kind, title.clone(), summary.clone());
                input.summary = summary;
                input.attrs_json = attrs;
                input.tags = item.scope_dims.clone();
                input.status = Some(status);
                input.sensitivity = sensitivity;
                match store.put(input) {
                    Ok(rec) => {
                        existing_by_key.insert(lookup_key, rec.id.clone());
                        report.upserted_ids.push(rec.id);
                    }
                    Err(_) => report.skipped += 1,
                }
            }
        }

        Ok(report)
    }

    async fn render_compact_asset_index(
        &self,
        ctx: &PluginContext,
        max_chars: usize,
    ) -> CoreResult<Option<String>> {
        self.render_session_anchor_inner(ctx, max_chars).await
    }
}
