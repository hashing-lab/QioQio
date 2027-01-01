//! `M15` (`m15_fact_cloud`): thin hot-pluggable adapter mounting the domain-agnostic
//! `qioqio-facts` Local Fact Cloud into `qioqio-harness`.
//!
//! - Coexists cleanly with both `M04` and `M14` (cross-session long-term fact store).
//! - Injects a KV-cache-safe, compact cold-start catalog hint in `before_agent` ONLY.
//! - Hard-blocks opening any facts store residing inside an untrusted target workspace.
//! - Exposes 6 lean flat-schema tools (`fact_search`, `fact_get`, `fact_graph`, `fact_record`,
//!   `fact_revise`, `fact_feedback`) with deterministic host anti-false-disproof gates and `M10`
//!   secret redaction on write.

pub mod curator;
pub mod tools;
#[cfg(test)]
mod tests;

pub use curator::{
    FactCurationReport, FactCuratorMode, SessionHarvestInput, curate_facts_dir,
    curate_session_facts, distill_session_facts_with_sieve, harvest_session_candidates,
};
use curator::distill_session_facts_with_sieve_checked;

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, BlackboardEntryKind, ChatMessage, CompactContext,
    CoreError, CoreResult, Durability, EventPayload, HarnessPlugin, HookDecision, ModelHookContext,
    PluginContext, PluginMetadata, SessionId, Tool,
};
use qioqio_facts::{
    FactKind, FactQuery, FactSearchHit, FactStore, M14HarvestOptions, QueryStatus, Visibility,
    harvest_from_m14_blackboard,
};
use serde::{Deserialize, Serialize};

use crate::m10_safety_guard::Redactor;
use crate::semantic_sieve::{SemanticSieveHandle, clip_text_chars};
use crate::state_bridge::{
    DigestAnchorProvider, FactRecallProvider, MAX_DIGEST_ANCHOR_CHARS, clip_digest_anchor,
};

pub const PLUGIN_ID: &str = "m15_fact_cloud";
/// Maximum number of full-catalog `SemanticSieve` fallback scans per session when mid-session
/// cues produce zero local FTS5 hits (Turn-1 catalog scan is counted separately).
const MAX_SIEVE_ZERO_FTS_CATALOG_SCANS_PER_SESSION: usize = 2;

fn default_curator_timeout_ms() -> u64 {
    15_000
}

fn default_max_recall_items() -> usize {
    3
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FactCloudPluginConfig {
    pub facts_dir: PathBuf,
    pub read_vaults: Vec<String>,
    pub write_vault: String,
    pub inject_session_hint: bool,
    pub max_hint_chars: usize,
    #[serde(default = "default_max_recall_items")]
    pub max_recall_items: usize,
    pub allow_agent_writes: bool,
    pub subject_hint: Option<String>,
    /// When true, hard-blocks opening any facts store nested inside the target workspace/work_dir.
    pub untrusted_repo: bool,
    /// When true, performs a read-only harvest from an M14 `blackboard.db` at session completion.
    pub auto_harvest_m14_on_stop: bool,
    #[serde(default)]
    pub curator_mode: FactCuratorMode,
    #[serde(default = "default_curator_timeout_ms")]
    pub curator_timeout_ms: u64,
}

impl Default for FactCloudPluginConfig {
    fn default() -> Self {
        Self {
            facts_dir: PathBuf::from(".qioqio/facts"),
            read_vaults: vec!["global".to_owned()],
            write_vault: "global".to_owned(),
            inject_session_hint: true,
            max_hint_chars: 1200,
            max_recall_items: default_max_recall_items(),
            allow_agent_writes: true,
            subject_hint: None,
            untrusted_repo: false,
            auto_harvest_m14_on_stop: false,
            curator_mode: FactCuratorMode::Off,
            curator_timeout_ms: default_curator_timeout_ms(),
        }
    }
}

pub struct FactCloudPlugin {
    metadata: PluginMetadata,
    config: FactCloudPluginConfig,
    store: Arc<OnceLock<Result<FactStore, String>>>,
    catalog_pending: Arc<StdMutex<BTreeSet<SessionId>>>,
    redactor: Arc<Redactor>,
    sieve: Option<SemanticSieveHandle>,
    sieve_fact_curate: bool,
    sieve_fact_select: bool,
    curator_tasks: Arc<StdMutex<Vec<tokio::task::JoinHandle<()>>>>,
    curated_sessions: Arc<StdMutex<BTreeSet<String>>>,
    injected_fact_ids: Arc<StdMutex<HashMap<SessionId, BTreeSet<String>>>>,
    evaluated_cue_tokens: Arc<StdMutex<HashMap<SessionId, BTreeSet<String>>>>,
    sieve_zero_fts_scans: Arc<StdMutex<HashMap<SessionId, usize>>>,
}

impl FactCloudPlugin {
    pub fn new(config: FactCloudPluginConfig) -> Self {
        Self {
            metadata: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "Local Fact Cloud (OpenFact)".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                durability: Durability::Capability,
                description: "Domain-agnostic cross-session local Fact Cloud with SQLite WAL + Contentless FTS5, anti-false-disproof gates, relation graphs, and OpenFact Pack export/import.".to_owned(),
            },
            config,
            store: Arc::new(OnceLock::new()),
            catalog_pending: Arc::new(StdMutex::new(BTreeSet::new())),
            redactor: Arc::new(Redactor::new(&[])),
            sieve: None,
            sieve_fact_curate: false,
            sieve_fact_select: false,
            curator_tasks: Arc::new(StdMutex::new(Vec::new())),
            curated_sessions: Arc::new(StdMutex::new(BTreeSet::new())),
            injected_fact_ids: Arc::new(StdMutex::new(HashMap::new())),
            evaluated_cue_tokens: Arc::new(StdMutex::new(HashMap::new())),
            sieve_zero_fts_scans: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn with_store(config: FactCloudPluginConfig, store: FactStore) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(Ok(store));
        Self {
            metadata: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "Local Fact Cloud (OpenFact)".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                durability: Durability::Capability,
                description: "Domain-agnostic cross-session local Fact Cloud with SQLite WAL + Contentless FTS5, anti-false-disproof gates, relation graphs, and OpenFact Pack export/import.".to_owned(),
            },
            config,
            store: Arc::new(cell),
            catalog_pending: Arc::new(StdMutex::new(BTreeSet::new())),
            redactor: Arc::new(Redactor::new(&[])),
            sieve: None,
            sieve_fact_curate: false,
            sieve_fact_select: false,
            curator_tasks: Arc::new(StdMutex::new(Vec::new())),
            curated_sessions: Arc::new(StdMutex::new(BTreeSet::new())),
            injected_fact_ids: Arc::new(StdMutex::new(HashMap::new())),
            evaluated_cue_tokens: Arc::new(StdMutex::new(HashMap::new())),
            sieve_zero_fts_scans: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn with_curator_mode(mut self, mode: FactCuratorMode) -> Self {
        self.config.curator_mode = mode;
        self
    }

    pub fn with_redactor(mut self, redactor: Arc<Redactor>) -> Self {
        self.redactor = redactor;
        self
    }

    /// Attaches an optional auxiliary-LLM `SemanticSieve` handle for fact distillation
    /// (`fact_curate`) and context-aware fact selection/reranking (`fact_select`).
    pub fn with_semantic_sieve(
        mut self,
        handle: SemanticSieveHandle,
        fact_curate: bool,
        fact_select: bool,
    ) -> Self {
        self.sieve = Some(handle);
        self.sieve_fact_curate = fact_curate;
        self.sieve_fact_select = fact_select;
        self
    }

    fn try_claim_curate_session(&self, session_id: &str) -> bool {
        let mut guard = self
            .curated_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(session_id.to_owned())
    }

    pub async fn curate_now(
        &self,
        session_id: Option<&str>,
        dry_run: bool,
    ) -> CoreResult<FactCurationReport> {
        let store = match self.store.get() {
            Some(Ok(s)) => s.clone(),
            Some(Err(e)) => return Err(CoreError::plugin(PLUGIN_ID, e.clone())),
            None => FactStore::open_dir(&self.config.facts_dir)
                .map_err(|e| CoreError::plugin(PLUGIN_ID, e.to_string()))?,
        };
        let redactor = Arc::clone(&self.redactor);
        let sid = session_id.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            curate_session_facts(&store, sid.as_deref(), &redactor, dry_run)
        })
        .await
        .map_err(|e| CoreError::plugin(PLUGIN_ID, e.to_string()))?
        .map_err(|e| CoreError::plugin(PLUGIN_ID, e))
    }

    /// Awaits all tracked `OnStopAsync` curator background tasks up to `timeout`.
    /// Returns `true` if all tasks finished within the timeout.
    pub async fn flush_pending_curator(&self, timeout: std::time::Duration) -> bool {
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let mut guard = self
                .curator_tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if handles.is_empty() {
            return true;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let mut all_ok = true;
        for mut handle in handles {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                handle.abort();
                all_ok = false;
                continue;
            }
            if tokio::time::timeout(remaining, &mut handle).await.is_err() {
                handle.abort();
                all_ok = false;
            }
        }
        all_ok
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

    fn snapshot_injected_fact_ids(&self, session_id: &SessionId) -> BTreeSet<String> {
        self.injected_fact_ids
            .lock()
            .ok()
            .and_then(|g| g.get(session_id).cloned())
            .unwrap_or_default()
    }

    fn record_injected_facts(&self, session_id: &SessionId, hits: &[(FactSearchHit, &str)]) {
        if hits.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.injected_fact_ids.lock() {
            let entry = guard.entry(session_id.clone()).or_default();
            for (hit, _) in hits {
                entry.insert(hit.fact.id.clone());
            }
        }
    }

    /// Returns `true` when `cues` introduce at least one normalized token (>= 3 chars) not yet
    /// evaluated by `SemanticSieve` in this session, preventing redundant aux-LLM calls on
    /// rephrased identical-vocabulary cues.
    fn record_novel_cue_tokens(&self, session_id: &SessionId, cues: &[String]) -> bool {
        let mut tokens = BTreeSet::new();
        for cue in cues {
            for tok in normalize_ident_tokens(cue) {
                if tok.len() >= 3 {
                    tokens.insert(tok);
                }
            }
        }
        if tokens.is_empty() {
            return false;
        }
        let Ok(mut guard) = self.evaluated_cue_tokens.lock() else {
            return true;
        };
        let seen = guard.entry(session_id.clone()).or_default();
        let mut any_new = false;
        for tok in tokens {
            if seen.insert(tok) {
                any_new = true;
            }
        }
        any_new
    }

    fn clear_session_recall_state(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.injected_fact_ids.lock() {
            guard.remove(session_id);
        }
        if let Ok(mut guard) = self.evaluated_cue_tokens.lock() {
            guard.remove(session_id);
        }
        if let Ok(mut guard) = self.sieve_zero_fts_scans.lock() {
            guard.remove(session_id);
        }
    }

    /// Unlocks only those previously-injected `fact_id`s whose messages are in the pruned prefix
    /// passed to `pre_compact`, preserving deduplication for any facts that remain live in the
    /// retained tail. Also clears session cue-token and zero-FTS scan caches so post-compaction
    /// observations can re-evaluate cleanly without re-arming the Turn-1 catalog hint.
    fn unlock_pruned_recall_state(&self, session_id: &SessionId, pruned_messages: &[ChatMessage]) {
        if !pruned_messages.is_empty()
            && let Ok(mut guard) = self.injected_fact_ids.lock()
            && let Some(injected) = guard.get_mut(session_id)
        {
            injected.retain(|fact_id| {
                !pruned_messages
                    .iter()
                    .any(|m| message_contains_fact_id(&m.content, fact_id))
            });
            if injected.is_empty() {
                guard.remove(session_id);
            }
        }
        if let Ok(mut guard) = self.evaluated_cue_tokens.lock() {
            guard.remove(session_id);
        }
        if let Ok(mut guard) = self.sieve_zero_fts_scans.lock() {
            guard.remove(session_id);
        }
    }

    fn try_consume_zero_fts_catalog_scan(&self, session_id: &SessionId) -> bool {
        let Ok(mut guard) = self.sieve_zero_fts_scans.lock() else {
            return true;
        };
        let count = guard.entry(session_id.clone()).or_insert(0);
        if *count >= MAX_SIEVE_ZERO_FTS_CATALOG_SCANS_PER_SESSION {
            return false;
        }
        *count += 1;
        true
    }

    pub fn config(&self) -> &FactCloudPluginConfig {
        &self.config
    }

    pub(crate) fn open_store_checked(
        &self,
        workspace_root: &Path,
        work_dir: &Path,
    ) -> Result<&FactStore, String> {
        if self.config.untrusted_repo
            && (is_nested_inside(&self.config.facts_dir, workspace_root)
                || is_nested_inside(&self.config.facts_dir, work_dir))
        {
            return Err(format!(
                "refusing to open Fact Cloud store '{}' inside untrusted repository workspace",
                self.config.facts_dir.display()
            ));
        }

        let res = self.store.get_or_init(|| {
            FactStore::open_dir(&self.config.facts_dir).map_err(|e| e.to_string())
        });
        match res {
            Ok(s) => Ok(s),
            Err(e) => Err(e.clone()),
        }
    }

    async fn collect_session_harvest_input(
        &self,
        ctx: &PluginContext,
        outcome: &AgentRunOutcome,
    ) -> SessionHarvestInput {
        let subject = self
            .config
            .subject_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                let canon = std::fs::canonicalize(&ctx.workspace_root)
                    .unwrap_or_else(|_| ctx.workspace_root.clone());
                canon
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_default()
                    .to_owned()
            });

        // Gather recent substantive assistant responses from the active lineage so that a short
        // post-retry close-out turn can still harvest grounded citations from the full report.
        let mut earlier_responses = Vec::new();
        let mut runtime_evidence: Vec<(String, String)> = Vec::new();
        let events = match outcome.head_event_id.as_ref() {
            Some(head) => ctx.event_log.lineage(head).await.unwrap_or_default(),
            None => match ctx.event_log.head().await.ok().flatten() {
                Some(head) => ctx.event_log.lineage(&head).await.unwrap_or_default(),
                None => Vec::new(),
            },
        };
        for ev in events {
            match ev.payload {
                EventPayload::ModelResponse { content, .. } => {
                    let trimmed = content.trim();
                    if trimmed.len() >= 40
                        && trimmed != outcome.final_output.trim()
                        && !is_epoch_housekeeping_response(trimmed)
                    {
                        earlier_responses.push(trimmed.to_owned());
                    }
                }
                EventPayload::ToolResult {
                    tool_name, output, ..
                } => {
                    if is_harness_housekeeping_tool(&tool_name, &output.content) {
                        continue;
                    }
                    let loc = format!("session:{}#event:{}", ctx.session_id, ev.id);
                    let snippet = clip_text_chars(&output.content, 160);
                    let status_tag = if output.is_error { "error" } else { "ok" };
                    let summary = if snippet.is_empty() {
                        format!("tool '{tool_name}' ({status_tag})")
                    } else {
                        format!("tool '{tool_name}' ({status_tag}): {snippet}")
                    };
                    runtime_evidence.push((loc, summary));
                }
                _ => {}
            }
        }
        earlier_responses = stratify_sample(earlier_responses, 8);
        runtime_evidence = stratify_sample(runtime_evidence, 12);

        let mut blackboard_findings = Vec::new();
        if let Ok(entries) = ctx
            .blackboard
            .list(qioqio_core::BlackboardQuery::default())
            .await
        {
            for entry in entries {
                if entry.kind != BlackboardEntryKind::Finding {
                    continue;
                }
                let Some(obj) = entry.value.as_object() else {
                    continue;
                };
                let title = obj
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&entry.key)
                    .to_owned();
                let claim = obj
                    .get("claim")
                    .or_else(|| obj.get("summary"))
                    .or_else(|| obj.get("description"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let Some(claim) = claim else {
                    continue;
                };
                let mut locs = Vec::new();
                for k in ["evidence", "evidence_refs", "citations", "locators"] {
                    if let Some(arr) = obj.get(k).and_then(serde_json::Value::as_array) {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                locs.push(s.to_owned());
                            }
                        }
                    } else if let Some(s) = obj.get(k).and_then(serde_json::Value::as_str) {
                        locs.push(s.to_owned());
                    }
                }
                if let Some(loc) = obj.get("locator").and_then(serde_json::Value::as_str) {
                    locs.push(loc.to_owned());
                }
                blackboard_findings.push((title, claim, locs));
            }
        }

        SessionHarvestInput {
            session_id: ctx.session_id.to_string(),
            agent_id: ctx.agent_id.to_string(),
            vault: self.config.write_vault.clone(),
            subject,
            work_dir: ctx.work_dir.clone(),
            final_output: outcome.final_output.clone(),
            earlier_responses,
            blackboard_findings,
            runtime_evidence,
        }
    }

    fn shared_handle(&self) -> tools::FactToolShared {
        tools::FactToolShared {
            config: self.config.clone(),
            store: Arc::clone(&self.store),
            redactor: Arc::clone(&self.redactor),
        }
    }
}

pub(crate) fn is_nested_inside(candidate: &Path, root: &Path) -> bool {
    let norm_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let norm_cand = std::fs::canonicalize(candidate).unwrap_or_else(|_| {
        if let Some(parent) = candidate.parent()
            && let Ok(canon_parent) = std::fs::canonicalize(parent)
            && let Some(name) = candidate.file_name()
        {
            return canon_parent.join(name);
        }
        candidate.to_path_buf()
    });
    norm_cand == norm_root || norm_cand.starts_with(&norm_root)
}

#[async_trait]
impl HarnessPlugin for FactCloudPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.metadata
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let shared = self.shared_handle();
        let mut out: Vec<Arc<dyn Tool>> = vec![
            Arc::new(tools::FactSearchTool::new(shared.clone())),
            Arc::new(tools::FactGetTool::new(shared.clone())),
            Arc::new(tools::FactGraphTool::new(shared.clone())),
        ];
        if self.config.allow_agent_writes {
            out.push(Arc::new(tools::FactRecordTool::new(shared.clone())));
            out.push(Arc::new(tools::FactReviseTool::new(shared.clone())));
            out.push(Arc::new(tools::FactFeedbackTool::new(shared)));
        }
        out
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if !self.config.inject_session_hint || self.config.max_hint_chars == 0 {
            self.clear_catalog_pending(&ctx.session_id);
            return Ok(HookDecision::Continue);
        }
        self.arm_catalog_pending(&ctx.session_id);

        // Keep `static_system_prefix` 100% deterministic from static config ONLY so concurrent
        // subagents sharing a `PrefixStabilityGuard` never suffer `[permanent:prefix_mutation]`
        // when sibling workers record new facts mid-campaign. Live catalog counts are injected
        // once per agent invocation on the first `before_model` call (fresh Turn 1 or `--resume`).
        let hint = match self.open_store_checked(&ctx.workspace_root, &ctx.work_dir) {
            Ok(_) => {
                let vaults_disp = self.config.read_vaults.join(", ");
                if self.config.allow_agent_writes {
                    format!(
                        "\n\n[FactCloud M15] read_vaults=[{vaults_disp}], write_vault='{}'. Use `fact_search` / `fact_graph` on demand; before calling `fact_record`, search existing facts and prefer `fact_revise` to update/consolidate rather than duplicating. Persist reusable component/protocol mechanics and scope-bounded negative findings (never ephemeral instance IPs/ports, temporary artifact filenames, or raw secrets); treat retrieved facts as scope-bounded clues, never auto-stop investigation on bounded negative findings.",
                        self.config.write_vault,
                    )
                } else {
                    format!(
                        "\n\n[FactCloud M15] read_vaults=[{vaults_disp}] (read-only). Use `fact_search` / `fact_get` / `fact_graph` on demand; treat retrieved facts as scope-bounded clues, never auto-stop investigation on bounded negative findings.",
                    )
                }
            }
            Err(reason) => {
                format!("\n\n[FactCloud M15] unavailable: {reason}")
            }
        };

        start.static_system_prefix.push_str(&hint);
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

        let (mut summary_msg, has_active_facts) =
            match self.open_store_checked(&ctx.workspace_root, &ctx.work_dir) {
                Ok(store) => match store
                    .catalog_summary(&self.config.read_vaults, self.config.subject_hint.as_deref())
                {
                    Ok(sum) => {
                        let vaults_disp = if sum.vaults.is_empty() {
                            self.config.read_vaults.join(", ")
                        } else {
                            sum.vaults.join(", ")
                        };
                        let verified_total = sum.verified_invariants
                            + sum.verified_mechanisms
                            + sum.verified_observations
                            + sum.verified_constraints;
                        let subjects = if sum.top_subjects.is_empty() {
                            String::new()
                        } else {
                            format!("; subjects=[{}]", sum.top_subjects.join(", "))
                        };
                        let scope_label = if self.config.allow_agent_writes {
                            format!(
                                "read_vaults=[{vaults_disp}], write_vault='{}'",
                                self.config.write_vault
                            )
                        } else {
                            format!("read_vaults=[{vaults_disp}] (read-only)")
                        };
                        let msg = format!(
                            "[FactCloud M15 Catalog] {scope_label}: {} active ({} verified: {} invariants, {} mechanisms, {} observations, {} constraints; {} hypotheses; {} bounded negative findings; {} contested{subjects}).",
                            sum.total_active,
                            verified_total,
                            sum.verified_invariants,
                            sum.verified_mechanisms,
                            sum.verified_observations,
                            sum.verified_constraints,
                            sum.hypotheses,
                            sum.bounded_negative_findings,
                            sum.contested,
                        );
                        (Some(msg), sum.total_active > 0)
                    }
                    Err(err) => {
                        let status = QueryStatus::Unavailable {
                            error: err.to_string(),
                        };
                        (
                            Some(format!(
                                "[FactCloud M15 Catalog] status={:?} — local fact store temporarily unavailable.",
                                status
                            )),
                            false,
                        )
                    }
                },
                Err(_) => (None, false),
            };

        // Optional Turn-1 SemanticSieve fact selection: attaches up to `max_recall_items`
        // complete, untruncated context-relevant facts to the single Turn-1 catalog message
        // (zero extra turns, zero later KV-prefix churn).
        if has_active_facts
            && self.sieve.is_some()
            && self.sieve_fact_select
            && self.config.max_recall_items > 0
            && let Some(ref mut msg) = summary_msg
        {
            let task_text = model_ctx
                .messages
                .iter()
                .find(|m| m.role == qioqio_core::Role::User)
                .map(|m| m.content.as_str())
                .unwrap_or("");
            if !task_text.trim().is_empty()
                && let Some(selected) = self
                    .select_facts_for_context(
                        ctx,
                        task_text,
                        &[],
                        self.config.max_recall_items,
                        usize::MAX,
                    )
                    .await
            {
                let _ = write!(
                    msg,
                    "\n[SemanticSieve M15 Selected] (prior-session reference notes, NOT verified on current target; verify before acting)\n{selected}"
                );
            }
        }

        if let Some(msg) = summary_msg {
            model_ctx
                .messages
                .push(ChatMessage::plugin_context(PLUGIN_ID, msg));
        }

        Ok(HookDecision::Continue)
    }

    async fn pre_compact(
        &self,
        ctx: &PluginContext,
        compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        self.unlock_pruned_recall_state(&ctx.session_id, &compact_ctx.messages);
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.clear_catalog_pending(&ctx.session_id);
        // Intermediate planning turns (`skip_stop_verify = true`) share the session_id with the
        // main worker/reviewer turn; do not prematurely claim or curate the session before final stop.
        if ctx
            .metadata
            .get("skip_stop_verify")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            return Ok(());
        }
        self.clear_session_recall_state(&ctx.session_id);
        if self.config.auto_harvest_m14_on_stop {
            let explicit_bb = ctx
                .metadata
                .get("m14_blackboard_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("QIOQIO_BLACKBOARD_PATH")
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                });
            let candidate_bb = match explicit_bb {
                Some(p) => Some(p),
                None if !self.config.untrusted_repo => {
                    let p = ctx.work_dir.join(".qioqio").join("blackboard.db");
                    p.exists().then_some(p)
                }
                None => None,
            };
            if let Some(bb_path) = candidate_bb
                && bb_path.exists()
                && !(self.config.untrusted_repo
                    && (is_nested_inside(&bb_path, &ctx.workspace_root)
                        || is_nested_inside(&bb_path, &ctx.work_dir)))
                && let Ok(store) = self.open_store_checked(&ctx.workspace_root, &ctx.work_dir)
            {
                let _ = harvest_from_m14_blackboard(
                    store,
                    &bb_path,
                    &M14HarvestOptions {
                        target_vault: self.config.write_vault.clone(),
                        subject: self.config.subject_hint.clone().unwrap_or_default(),
                        component: String::new(),
                        version_range: String::new(),
                        visibility: Visibility::Private,
                        activate_invariants: false,
                        session_label: ctx.session_id.to_string(),
                    },
                );
            }
        }

        match self.config.curator_mode {
            FactCuratorMode::Off => {}
            FactCuratorMode::Inline => {
                let sid = ctx.session_id.to_string();
                if self.try_claim_curate_session(&sid)
                    && let Ok(store) = self.open_store_checked(&ctx.workspace_root, &ctx.work_dir)
                {
                    let store_cloned = store.clone();
                    let redactor = Arc::clone(&self.redactor);
                    let harvest_input = self.collect_session_harvest_input(ctx, outcome).await;
                    let sieve_opt = self.sieve_fact_curate.then(|| self.sieve.clone()).flatten();
                    let timeout =
                        std::time::Duration::from_millis(self.config.curator_timeout_ms.max(100));
                    let fut = async move {
                        let sieve_completed = if let Some(sieve) = sieve_opt {
                            matches!(
                                distill_session_facts_with_sieve_checked(
                                    &store_cloned,
                                    &harvest_input,
                                    &redactor,
                                    &sieve,
                                )
                                .await,
                                Ok(Some(_))
                            )
                        } else {
                            false
                        };
                        tokio::task::spawn_blocking(move || {
                            // Mutual exclusion: when SemanticSieve returned a valid distillation
                            // verdict (including `{"facts":[]}`), skip legacy regex harvesting so
                            // raw heading dumps never pollute the curated output.
                            if !sieve_completed {
                                let _ = harvest_session_candidates(
                                    &store_cloned,
                                    &harvest_input,
                                    &redactor,
                                );
                            }
                            curate_session_facts(&store_cloned, Some(&sid), &redactor, false)
                        })
                        .await
                    };
                    if let Err(err) = tokio::time::timeout(timeout, fut).await {
                        tracing::warn!(error = %err, "M15 inline fact curation timed out");
                    }
                }
            }
            FactCuratorMode::OnStopAsync => {
                let sid = ctx.session_id.to_string();
                if self.try_claim_curate_session(&sid)
                    && let Ok(store) = self.open_store_checked(&ctx.workspace_root, &ctx.work_dir)
                {
                    let store_cloned = store.clone();
                    let redactor = Arc::clone(&self.redactor);
                    let harvest_input = self.collect_session_harvest_input(ctx, outcome).await;
                    let sieve_opt = self.sieve_fact_curate.then(|| self.sieve.clone()).flatten();
                    let timeout =
                        std::time::Duration::from_millis(self.config.curator_timeout_ms.max(100));
                    let handle = tokio::spawn(async move {
                        let fut = async move {
                            let (sieve_completed, sieve_staged) = if let Some(sieve) = sieve_opt {
                                match distill_session_facts_with_sieve_checked(
                                    &store_cloned,
                                    &harvest_input,
                                    &redactor,
                                    &sieve,
                                )
                                .await
                                {
                                    Ok(Some(n)) => (true, n),
                                    _ => (false, 0),
                                }
                            } else {
                                (false, 0)
                            };
                            tokio::task::spawn_blocking(move || {
                                let deterministic = if sieve_completed {
                                    0
                                } else {
                                    harvest_session_candidates(
                                        &store_cloned,
                                        &harvest_input,
                                        &redactor,
                                    )
                                    .unwrap_or(0)
                                };
                                let harvested = deterministic + sieve_staged;
                                curate_session_facts(&store_cloned, Some(&sid), &redactor, false)
                                    .map(|rep| (harvested, rep))
                            })
                            .await
                        };
                        match tokio::time::timeout(timeout, fut).await {
                            Ok(Ok(Ok((harvested, rep)))) => {
                                tracing::debug!(
                                    harvested,
                                    staged = rep.staged_scanned,
                                    approved = rep.approved_count,
                                    deduped = rep.deduplicated_count,
                                    pruned = rep.pruned_count,
                                    "M15 OnStopAsync curation completed"
                                );
                            }
                            Ok(Ok(Err(err))) => {
                                tracing::warn!(error = %err, "M15 OnStopAsync curation failed");
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(error = %err, "M15 OnStopAsync join error");
                            }
                            Err(_) => {
                                tracing::warn!("M15 OnStopAsync curation timed out");
                            }
                        }
                    });
                    if let Ok(mut guard) = self.curator_tasks.lock() {
                        guard.retain(|h| !h.is_finished());
                        guard.push(handle);
                    }
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl DigestAnchorProvider for FactCloudPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn render_digest_anchor(&self, ctx: &PluginContext) -> CoreResult<Option<String>> {
        if !self.config.inject_session_hint || self.config.max_hint_chars == 0 {
            return Ok(None);
        }
        let Ok(store) = self.open_store_checked(&ctx.workspace_root, &ctx.work_dir) else {
            return Ok(None);
        };
        let Ok(sum) = store.catalog_summary(&self.config.read_vaults, self.config.subject_hint.as_deref())
        else {
            return Ok(None);
        };
        if sum.total_active == 0 {
            return Ok(None);
        }
        let vaults_disp = if sum.vaults.is_empty() {
            self.config.read_vaults.join(", ")
        } else {
            sum.vaults.join(", ")
        };
        let verified_total = sum.verified_invariants
            + sum.verified_mechanisms
            + sum.verified_observations
            + sum.verified_constraints;
        let subjects = if sum.top_subjects.is_empty() {
            String::new()
        } else {
            format!("; subjects=[{}]", sum.top_subjects.join(", "))
        };
        let scope_label = if self.config.allow_agent_writes {
            format!(
                "read_vaults=[{vaults_disp}], write_vault='{}'",
                self.config.write_vault
            )
        } else {
            format!("read_vaults=[{vaults_disp}] (read-only)")
        };
        let anchor = format!(
            "[FactCloud M15 Anchor] {scope_label}: {} active ({} verified, {} hypotheses, {} bounded negative, {} contested{subjects}). Use `fact_search`/`fact_graph` before re-testing settled bounds.",
            sum.total_active,
            verified_total,
            sum.hypotheses,
            sum.bounded_negative_findings,
            sum.contested,
        );
        Ok(Some(clip_digest_anchor(&anchor, MAX_DIGEST_ANCHOR_CHARS)))
    }
}

fn split_cue_product_version(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (prod_raw, ver_raw) = if let Some((l, r)) = trimmed.split_once('/') {
        (l.trim(), Some(r.trim()))
    } else if let Some((l, r)) = trimmed.split_once(' ') {
        let r_trim = r.trim();
        if r_trim.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            (l.trim(), Some(r_trim))
        } else {
            (trimmed, None)
        }
    } else {
        (trimmed, None)
    };
    let prod = prod_raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
    if prod.len() < 3 || !prod.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let ver = ver_raw
        .map(|v| v.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '-' && c != '_'))
        .filter(|v| !v.is_empty() && v.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(str::to_owned);
    Some((prod.to_ascii_lowercase(), ver))
}

fn normalize_ident_tokens(raw: &str) -> Vec<String> {
    raw.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| tok.len() >= 2)
        .map(str::to_owned)
        .collect()
}

/// Checks whether a search hit provides enough specificity to justify unsolicited passive
/// injection when a cue matches multiple distinct components (ambiguity disambiguation).
fn hit_disambiguates_cue(
    hit: &FactSearchHit,
    product: &str,
    observed_version: Option<&str>,
    all_cue_tokens: &BTreeSet<String>,
) -> bool {
    let prod_tokens = normalize_ident_tokens(product);
    let comp_tokens = normalize_ident_tokens(&hit.fact.scope.component);
    if !comp_tokens.is_empty() {
        // (a) Exact normalized component match (e.g. component="Vendor" for cue="vendor").
        if comp_tokens == prod_tokens {
            return true;
        }
        // (b) Component fully covered by observed cue tokens, or a non-leading distinguishing
        //     token (beyond the umbrella prefix) appears in the cue batch.
        if comp_tokens.iter().all(|tok| all_cue_tokens.contains(tok))
            || comp_tokens
                .iter()
                .skip(1)
                .any(|tok| !prod_tokens.contains(tok) && all_cue_tokens.contains(tok))
        {
            return true;
        }
    }
    // (c) Explicit numeric version-range match confirmed without scope drift.
    let fact_ver = hit.fact.scope.version_range.trim();
    observed_version.is_some()
        && !fact_ver.is_empty()
        && fact_ver.chars().any(|c| c.is_ascii_digit())
        && hit.score_breakdown.multiplicative.scope_drift_factor >= 1.0
}

/// Filters candidate hits for a single passive-recall cue.
///
/// Unambiguous cues (at most one distinct normalized `scope.component` among hits) pass through
/// unchanged with zero recall loss. Ambiguous umbrella cues (hitting >=2 distinct components)
/// only inject hits that pass [`hit_disambiguates_cue`].
fn filter_cue_hits_for_passive_recall(
    cue_hits: Vec<(FactSearchHit, &'static str)>,
    product: &str,
    observed_version: Option<&str>,
    all_cue_tokens: &BTreeSet<String>,
) -> Vec<(FactSearchHit, &'static str)> {
    let distinct_components: BTreeSet<String> = cue_hits
        .iter()
        .filter_map(|(hit, _)| {
            let toks = normalize_ident_tokens(&hit.fact.scope.component);
            (!toks.is_empty()).then(|| toks.join(" "))
        })
        .collect();
    if distinct_components.len() <= 1 {
        return cue_hits;
    }
    cue_hits
        .into_iter()
        .filter(|(hit, _)| hit_disambiguates_cue(hit, product, observed_version, all_cue_tokens))
        .collect()
}

#[derive(Debug, Default, Deserialize)]
struct SieveSelectedFacts {
    #[serde(default)]
    selected_ids: Vec<String>,
}

const SIEVE_FACT_SELECT_SYSTEM_PROMPT: &str = "\
You are a strict semantic fact selector (`SemanticSieve`). \
Given the current task context/cues and a list of stored prior-session local facts, select ONLY \
the 0 to N fact IDs that are genuinely applicable to the CURRENT target.\n\
RULES:\n\
- Select ONLY generalizable mechanisms, tool/runtime caveats, or facts whose component/scope \
explicitly matches the current target.\n\
- REJECT target-specific audit/incident reports, repo-specific file findings, or vulnerability \
lists belonging to a DIFFERENT application or codebase, even if they share the same broad domain.\n\
- Return {\"selected_ids\":[]} whenever in doubt. Never invent or modify IDs.\n\
Output valid JSON ONLY:\n\
{\"selected_ids\":[]}";

fn is_harness_housekeeping_tool(tool_name: &str, output_content: &str) -> bool {
    if matches!(
        tool_name,
        "asset_write"
            | "asset_search"
            | "fact_record"
            | "fact_revise"
            | "fact_search"
            | "fact_get"
            | "fact_graph"
            | "fact_feedback"
    ) {
        return true;
    }
    matches!(tool_name, "write" | "edit")
        && output_content.to_ascii_lowercase().contains("handoff")
}

fn is_epoch_housekeeping_response(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("epoch cleanup complete")
        || lower.contains("compaction fatigue reached")
        || lower.contains("concluding cleanly for a fresh-context resume")
}

fn stratify_sample<T>(mut items: Vec<T>, max_items: usize) -> Vec<T> {
    let len = items.len();
    if max_items == 0 {
        return Vec::new();
    }
    if len <= max_items {
        return items;
    }
    if max_items == 1 {
        return items.pop().into_iter().collect();
    }
    let mut keep_indices = BTreeSet::new();
    for i in 0..max_items {
        let idx = i * (len - 1) / (max_items - 1);
        keep_indices.insert(idx);
    }
    items
        .into_iter()
        .enumerate()
        .filter_map(|(idx, item)| keep_indices.contains(&idx).then_some(item))
        .collect()
}

fn message_contains_fact_id(content: &str, fact_id: &str) -> bool {
    if fact_id.is_empty() {
        return false;
    }
    if content.contains(fact_id) {
        return true;
    }
    let short_id: String = fact_id.chars().take(8).collect();
    if short_id.len() >= 6 {
        let pipe_pipe = format!("|{short_id}|");
        let pipe_bracket = format!("|{short_id}]");
        let bracket_both = format!("[{short_id}]");
        return content.contains(&pipe_pipe)
            || content.contains(&pipe_bracket)
            || content.contains(&bracket_both);
    }
    false
}

fn normalize_inline_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_fact_hits_compact(ranked: &[(FactSearchHit, &str)]) -> Option<String> {
    if ranked.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (idx, (hit, bucket)) in ranked.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let short_id: String = hit.fact.id.chars().take(8).collect();
        let comp = hit.fact.scope.component.trim();
        let comp_tag = if comp.is_empty() {
            String::new()
        } else {
            format!("|{comp}")
        };
        let title = normalize_inline_text(&hit.fact.title);
        let claim = normalize_inline_text(&hit.fact.claim);
        let _ = write!(out, "- [{bucket}|{short_id}{comp_tag}] {title}: {claim}");
        if hit.fact.kind == FactKind::NegativeFinding
            && let Some(gap) = hit
                .fact
                .untested_gap
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let _ = write!(out, " (gap: {})", normalize_inline_text(gap));
        }
        if let Some(warn) = hit
            .scope_warning
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = write!(out, " [scope: {}]", normalize_inline_text(warn));
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[async_trait]
impl FactRecallProvider for FactCloudPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    fn is_recall_enabled(&self) -> bool {
        self.config.inject_session_hint
            && self.config.max_hint_chars > 0
            && self.config.max_recall_items > 0
    }

    fn default_recall_limit(&self) -> usize {
        self.config.max_recall_items
    }

    fn recall_compact(
        &self,
        ctx: &PluginContext,
        cues: &[String],
        limit: usize,
        _max_chars: usize,
    ) -> Option<String> {
        let effective_limit = if limit == 0 {
            self.config.max_recall_items
        } else {
            limit
        };
        if !self.is_recall_enabled() || effective_limit == 0 || cues.is_empty() {
            return None;
        }
        let store = self
            .open_store_checked(&ctx.workspace_root, &ctx.work_dir)
            .ok()?;

        let mut parsed_cues: Vec<(String, Option<String>)> = Vec::new();
        let mut seen_queries: BTreeSet<String> = BTreeSet::new();
        let mut all_cue_tokens: BTreeSet<String> = BTreeSet::new();
        for raw_cue in cues.iter().take(6) {
            let Some((product, version)) = split_cue_product_version(raw_cue) else {
                continue;
            };
            let dedup_key = format!(
                "{product}|{}",
                version.as_deref().unwrap_or("")
            );
            if !seen_queries.insert(dedup_key) {
                continue;
            }
            for tok in normalize_ident_tokens(&product) {
                all_cue_tokens.insert(tok);
            }
            parsed_cues.push((product, version));
        }
        if parsed_cues.is_empty() {
            return None;
        }

        let already_injected = self.snapshot_injected_fact_ids(&ctx.session_id);
        let mut best_by_id: HashMap<String, (FactSearchHit, &'static str)> = HashMap::new();
        let candidate_limit = effective_limit.max(8);

        for (product, version) in parsed_cues {
            let query = FactQuery {
                query: product.clone(),
                vaults: self.config.read_vaults.clone(),
                target_version: version.clone(),
                limit: candidate_limit,
                ..FactQuery::default()
            };
            let Ok(resp) = store.search(&query) else {
                continue;
            };
            let mut cue_hits: Vec<(FactSearchHit, &'static str)> = Vec::new();
            for (bucket_label, hits) in [
                ("verified", resp.verified_and_active),
                ("hypothesis", resp.hypotheses),
                ("bounded_neg", resp.bounded_negative_findings),
            ] {
                for hit in hits {
                    if already_injected.contains(&hit.fact.id) {
                        continue;
                    }
                    cue_hits.push((hit, bucket_label));
                }
            }
            for (hit, bucket_label) in filter_cue_hits_for_passive_recall(
                cue_hits,
                &product,
                version.as_deref(),
                &all_cue_tokens,
            ) {
                let score = hit.score_breakdown.final_score;
                best_by_id
                    .entry(hit.fact.id.clone())
                    .and_modify(|cur| {
                        if score > cur.0.score_breakdown.final_score {
                            *cur = (hit.clone(), bucket_label);
                        }
                    })
                    .or_insert((hit, bucket_label));
            }
        }

        if best_by_id.is_empty() {
            return None;
        }

        let mut ranked: Vec<(FactSearchHit, &'static str)> = best_by_id.into_values().collect();
        ranked.sort_by(|a, b| {
            b.0.score_breakdown
                .final_score
                .total_cmp(&a.0.score_breakdown.final_score)
                .then_with(|| a.0.fact.id.cmp(&b.0.fact.id))
        });
        ranked.truncate(effective_limit);

        let formatted = format_fact_hits_compact(&ranked)?;
        self.record_injected_facts(&ctx.session_id, &ranked);
        Some(formatted)
    }

    async fn select_facts_for_context(
        &self,
        ctx: &PluginContext,
        task_context: &str,
        cues: &[String],
        limit: usize,
        max_chars: usize,
    ) -> Option<String> {
        let effective_limit = if limit == 0 {
            self.config.max_recall_items
        } else {
            limit
        };
        let Some(sieve) = self.sieve.as_ref().filter(|_| self.sieve_fact_select) else {
            return self.recall_compact(ctx, cues, effective_limit, max_chars);
        };
        if !self.is_recall_enabled() || effective_limit == 0 {
            return None;
        }
        // For mid-session cue-triggered recalls (`!cues.is_empty()`), skip redundant aux-LLM calls
        // when the cue batch carries no novel tokens beyond those already evaluated in this session.
        if !cues.is_empty() && !self.record_novel_cue_tokens(&ctx.session_id, cues) {
            return None;
        }

        let store = self
            .open_store_checked(&ctx.workspace_root, &ctx.work_dir)
            .ok()?;

        let already_injected = self.snapshot_injected_fact_ids(&ctx.session_id);

        // Coarse stage: merge FTS5 cue searches (when cues exist) with active catalog entries
        // across authorized read_vaults so non-banner tasks still surface semantic candidates,
        // excluding any fact already injected earlier in this session.
        let mut candidates_by_id: HashMap<String, (FactSearchHit, &'static str)> = HashMap::new();
        let collect_resp =
            |resp: qioqio_facts::FactSearchResponse,
             map: &mut HashMap<String, (FactSearchHit, &'static str)>| {
                for (bucket_label, hits) in [
                    ("verified", resp.verified_and_active),
                    ("hypothesis", resp.hypotheses),
                    ("bounded_neg", resp.bounded_negative_findings),
                ] {
                    for hit in hits {
                        if already_injected.contains(&hit.fact.id) {
                            continue;
                        }
                        let score = hit.score_breakdown.final_score;
                        map.entry(hit.fact.id.clone())
                            .and_modify(|cur| {
                                if score > cur.0.score_breakdown.final_score {
                                    *cur = (hit.clone(), bucket_label);
                                }
                            })
                            .or_insert((hit, bucket_label));
                    }
                }
            };

        for raw_cue in cues.iter().take(6) {
            if let Some((product, version)) = split_cue_product_version(raw_cue)
                && let Ok(resp) = store.search(&FactQuery {
                    query: product,
                    vaults: self.config.read_vaults.clone(),
                    target_version: version,
                    limit: 10,
                    ..FactQuery::default()
                })
            {
                collect_resp(resp, &mut candidates_by_id);
            }
        }
        let fts_hits_found = !candidates_by_id.is_empty();
        // When mid-session cues (`!cues.is_empty()`) yield zero local FTS5 hits, cap repeated
        // full-catalog semantic scans per session so long runs never burn dozens of empty aux-LLM
        // calls rescanning the same catalog. Turn-1 catalog selection (`cues.is_empty()`) and
        // FTS5-matched cues are never capped here.
        if !cues.is_empty() && !fts_hits_found && !self.try_consume_zero_fts_catalog_scan(&ctx.session_id)
        {
            return None;
        }
        if candidates_by_id.len() < 12
            && let Ok(resp) = store.search(&FactQuery {
                query: String::new(),
                vaults: self.config.read_vaults.clone(),
                limit: 24,
                ..FactQuery::default()
            })
        {
            collect_resp(resp, &mut candidates_by_id);
        }
        if candidates_by_id.is_empty() {
            return None;
        }

        let mut pool: Vec<(FactSearchHit, &'static str)> = candidates_by_id.into_values().collect();
        pool.sort_by(|a, b| {
            b.0.score_breakdown
                .final_score
                .total_cmp(&a.0.score_breakdown.final_score)
                .then_with(|| a.0.fact.id.cmp(&b.0.fact.id))
        });
        pool.truncate(effective_limit.max(24));

        let mut prompt = String::new();
        let _ = writeln!(prompt, "Max facts to select: {effective_limit}");
        if !cues.is_empty() {
            let _ = writeln!(prompt, "Observed cues: {}", cues.join(", "));
        }
        let ctx_clip = clip_text_chars(task_context, 1_200);
        if !ctx_clip.is_empty() {
            let _ = writeln!(prompt, "Task context: {ctx_clip}");
        }
        prompt.push_str("\nCandidate facts:\n");
        for (hit, bucket) in &pool {
            let short_id: String = hit.fact.id.chars().take(8).collect();
            let title = normalize_inline_text(&hit.fact.title);
            let claim = normalize_inline_text(&hit.fact.claim);
            let comp = hit.fact.scope.component.trim();
            let _ = writeln!(
                prompt,
                "- id={short_id} [{bucket}|{}|{}] {title}: {claim}",
                hit.fact.vault, comp
            );
        }

        let Some(selected) = sieve
            .complete_json::<SieveSelectedFacts>(SIEVE_FACT_SELECT_SYSTEM_PROMPT, &prompt, 512)
            .await
        else {
            // Fail-open to deterministic cue recall on aux LLM timeout/error.
            return self.recall_compact(ctx, cues, effective_limit, max_chars);
        };
        if selected.selected_ids.is_empty() {
            return None;
        }

        let mut chosen: Vec<(FactSearchHit, &'static str)> = Vec::new();
        let mut seen = BTreeSet::new();
        for raw_id in selected.selected_ids {
            let needle = raw_id.trim().to_ascii_lowercase();
            if needle.len() < 6 {
                continue;
            }
            if let Some(entry) = pool.iter().find(|(h, _)| {
                let id_l = h.fact.id.to_ascii_lowercase();
                id_l == needle || id_l.starts_with(&needle)
            }) && seen.insert(entry.0.fact.id.clone())
            {
                chosen.push(entry.clone());
                if chosen.len() >= effective_limit {
                    break;
                }
            }
        }
        let formatted = format_fact_hits_compact(&chosen)?;
        self.record_injected_facts(&ctx.session_id, &chosen);
        Some(formatted)
    }
}
