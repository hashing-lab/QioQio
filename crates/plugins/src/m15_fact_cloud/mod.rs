//! `M15` (`m15_fact_cloud`): thin hot-pluggable adapter mounting the domain-agnostic
//! `qioqio-facts` Local Fact Cloud into `qioqio-harness`.
//!
//! - Coexists cleanly with both `M04` and `M14` (cross-session long-term fact store).
//! - Injects a KV-cache-safe, compact cold-start catalog hint in `before_agent` ONLY.
//! - Hard-blocks opening any facts store residing inside an untrusted target workspace.
//! - Exposes 6 lean flat-schema tools (`fact_search`, `fact_get`, `fact_graph`, `fact_record`,
//!   `fact_revise`, `fact_feedback`) with deterministic host anti-false-disproof gates and `M10`
//!   secret redaction on write.

pub mod tools;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, ChatMessage, CoreResult, Durability, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionId, Tool,
};
use qioqio_facts::{
    FactKind, FactQuery, FactSearchHit, FactStore, M14HarvestOptions, QueryStatus, Visibility,
    harvest_from_m14_blackboard,
};
use serde::{Deserialize, Serialize};

use crate::m10_safety_guard::Redactor;
use crate::state_bridge::{
    DigestAnchorProvider, FactRecallProvider, MAX_DIGEST_ANCHOR_CHARS, MAX_FACT_RECALL_CHARS,
    clip_digest_anchor,
};

pub const PLUGIN_ID: &str = "m15_fact_cloud";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactCloudPluginConfig {
    pub facts_dir: PathBuf,
    pub read_vaults: Vec<String>,
    pub write_vault: String,
    pub inject_session_hint: bool,
    pub max_hint_chars: usize,
    pub allow_agent_writes: bool,
    pub subject_hint: Option<String>,
    /// When true, hard-blocks opening any facts store nested inside the target workspace/work_dir.
    pub untrusted_repo: bool,
    /// When true, performs a read-only harvest from an M14 `blackboard.db` at session completion.
    pub auto_harvest_m14_on_stop: bool,
}

impl Default for FactCloudPluginConfig {
    fn default() -> Self {
        Self {
            facts_dir: PathBuf::from(".qioqio/facts"),
            read_vaults: vec!["global".to_owned()],
            write_vault: "global".to_owned(),
            inject_session_hint: true,
            max_hint_chars: 1200,
            allow_agent_writes: true,
            subject_hint: None,
            untrusted_repo: false,
            auto_harvest_m14_on_stop: false,
        }
    }
}

pub struct FactCloudPlugin {
    metadata: PluginMetadata,
    config: FactCloudPluginConfig,
    store: Arc<OnceLock<Result<FactStore, String>>>,
    catalog_pending: Arc<StdMutex<BTreeSet<SessionId>>>,
    redactor: Arc<Redactor>,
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

        let summary_msg = match self.open_store_checked(&ctx.workspace_root, &ctx.work_dir) {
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
                    Some(format!(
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
                    ))
                }
                Err(err) => {
                    let status = QueryStatus::Unavailable {
                        error: err.to_string(),
                    };
                    Some(format!(
                        "[FactCloud M15 Catalog] status={:?} — local fact store temporarily unavailable.",
                        status
                    ))
                }
            },
            Err(_) => None,
        };

        if let Some(msg) = summary_msg {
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
        self.clear_catalog_pending(&ctx.session_id);
        if !self.config.auto_harvest_m14_on_stop {
            return Ok(());
        }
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
        let Some(bb_path) = candidate_bb else {
            return Ok(());
        };
        if !bb_path.exists() {
            return Ok(());
        }
        if self.config.untrusted_repo
            && (is_nested_inside(&bb_path, &ctx.workspace_root)
                || is_nested_inside(&bb_path, &ctx.work_dir))
        {
            return Ok(());
        }
        if let Ok(store) = self.open_store_checked(&ctx.workspace_root, &ctx.work_dir) {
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

fn clip_inline_chars(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let prefix: String = compact.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    } else {
        head
    }
}

impl FactRecallProvider for FactCloudPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    fn is_recall_enabled(&self) -> bool {
        self.config.inject_session_hint && self.config.max_hint_chars > 0
    }

    fn recall_compact(
        &self,
        ctx: &PluginContext,
        cues: &[String],
        limit: usize,
        max_chars: usize,
    ) -> Option<String> {
        if !self.config.inject_session_hint
            || self.config.max_hint_chars == 0
            || limit == 0
            || max_chars == 0
            || cues.is_empty()
        {
            return None;
        }
        let store = self
            .open_store_checked(&ctx.workspace_root, &ctx.work_dir)
            .ok()?;

        let mut best_by_id: HashMap<String, (FactSearchHit, &'static str)> = HashMap::new();
        let mut seen_queries: BTreeSet<String> = BTreeSet::new();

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
            let query = FactQuery {
                query: product,
                vaults: self.config.read_vaults.clone(),
                target_version: version,
                limit: limit.clamp(1, 5),
                ..FactQuery::default()
            };
            let Ok(resp) = store.search(&query) else {
                continue;
            };
            for (bucket_label, hits) in [
                ("verified", resp.verified_and_active),
                ("hypothesis", resp.hypotheses),
                ("bounded_neg", resp.bounded_negative_findings),
            ] {
                for hit in hits {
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
        ranked.truncate(limit.clamp(1, 5));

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
            let title = clip_inline_chars(&hit.fact.title, 72);
            let claim = clip_inline_chars(&hit.fact.claim, 130);
            let _ = write!(out, "- [{bucket}|{short_id}{comp_tag}] {title}: {claim}");
            if hit.fact.kind == FactKind::NegativeFinding
                && let Some(gap) = hit
                    .fact
                    .untested_gap
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let _ = write!(out, " (gap: {})", clip_inline_chars(gap, 64));
            }
            if let Some(warn) = hit
                .scope_warning
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, " [scope: {}]", clip_inline_chars(warn, 48));
            }
        }

        let cap = max_chars.min(MAX_FACT_RECALL_CHARS).min(self.config.max_hint_chars);
        let clipped = clip_digest_anchor(&out, cap);
        (!clipped.is_empty()).then_some(clipped)
    }
}
