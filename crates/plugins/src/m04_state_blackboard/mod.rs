//! `M04` (`m04_state_blackboard`): keyed semantic collaborative blackboard for build/planning modes.
//!
//! Physically separated from `M14` (`m14_frontier_ledger`):
//! - Provides 5 keyed semantic slots (`Constraints`, `InterfaceContracts`, `AcceptedDecisions`,
//!   `OpenConflicts`, `Artifacts`) with explicit `supersede_key` archival so active projections
//!   stay compact without stale draft accumulation.
//! - Retains core blackboard CRUD, intent locks, causal DAG export, and collaborative deliverables.
//! - Implements `state_bridge::StopGateProvider` (blocks only on critical `OpenConflicts` when
//!   configured) and `state_bridge::DigestAnchorProvider` (`<= 300`-token active contracts snapshot).

pub mod dag_html;
pub mod deliverables;
pub mod ledger;
pub mod slots;
pub mod store_jsonl;
pub mod store_sqlite;
pub mod tools;
pub mod tools_ledger;
pub mod tools_live_view;
pub mod tools_plan;
pub mod tools_schedule;
pub mod tools_todo;
pub mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_plugin;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardEntry, BlackboardLayer, BlackboardOp, BlackboardQuery,
    BlackboardStore, ChatMessage, CoreError, CoreResult, Durability, EventEnvelope, EventLog,
    EventPayload, HarnessPlugin, HookDecision, ModelHookContext, PluginContext, PluginMetadata,
    Role, SandboxHandle, SandboxProvider, SessionId, Tool, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_util::sync::CancellationToken;

use crate::m07_deterministic_verifier::VerifierCommand;
use crate::state_bridge::{DigestAnchorProvider, StopDecision, StopGateProvider};

pub use dag_html::export_dag_html;
pub use deliverables::{build_blackboard_snapshot, load_deliverables};
pub use ledger::{
    VerifiedEvidenceSnapshot, check_attempt_gate, load_attempts, verify_evidence_event,
};
pub use slots::{
    BlackboardSlotKind, SLOT_KEY_PREFIX, SlotEntryRecord, SlotStatus, SlotWriteOutcome,
    SlotWriteRequest, archive_superseded_entry, is_entry_inactive, list_active_slots,
    list_critical_open_conflicts, render_m04_digest_anchor, slot_storage_key, write_slot_entry,
};
pub use store_jsonl::{
    BlackboardValidationIssue, BlackboardValidationReport, JsonlGitConfig, JsonlGitStore,
    validate_jsonl_store,
};
pub use store_sqlite::SqliteWalStore;
pub use tools::rank_entries_for_query;
pub use tools_live_view::{
    LIVE_VIEWS_BLACKBOARD_KEY, LIVE_VIEWS_FILE_NAME, LiveViewTool, SessionLiveViewItem,
    SessionLiveViewList, read_session_live_views_file, save_session_live_views_file,
};
pub use tools_plan::{TASK_PLAN_BLACKBOARD_KEY, UpdatePlanTool};
pub use tools_schedule::ScheduleTool;
pub use tools_todo::{
    SessionTodoItem, SessionTodoList, SessionTodoStatus, TODOS_FILE_NAME, TodoTool,
    read_session_todos_file, save_session_todos_file, sync_plan_steps_to_session_todos,
};
pub use types::{
    ATTEMPT_KEY_PREFIX, AttemptGateDecision, AttemptRecord, AttemptStatus, AttemptWriteOutcome,
    AttemptWriteRequest, Blackboard, BlackboardDagEdge, BlackboardDagNode, BlackboardLedgerOptions,
    BlackboardPluginConfig, DELIVERABLE_KEY_PREFIX, DeliverableRecord, DeliverableStatus,
    DeliverableWriteRequest, EvidenceGrade, FactWriteOutcome, InputScope, LEDGER_QUERY_TOP_K,
    MAX_INTENT_LEASE_SECS, PLUGIN_ID, clamp_intent_lease_secs,
};

use deliverables::{
    CancelListeners, CommandVerifyTarget, record_deliverable_inner,
    try_auto_verify_deliverable_from_event_log, verify_deliverable_with_command_inner,
    verify_deliverable_with_event_inner,
};
use ledger::{FactWriteInput, record_attempt_with_options, record_fact_inner};
use store_sqlite::kind_to_str;
use tools::{
    BbClaimTool, BbDeleteTool, BbListTool, BbReadTool, BbReleaseTool, BbWriteTool, exec_bb_claim,
    exec_bb_delete, exec_bb_list, exec_bb_read, exec_bb_release,
};
use tools_ledger::{
    BbExportDagHtmlTool, BbRecordAttemptTool, BbRecordDeliverableTool, BbRecordFactTool,
    exec_bb_write_with_ledger, parse_attempt_request_from_args,
    parse_deliverable_request_from_args,
};

pub struct StateBlackboardPlugin {
    meta: PluginMetadata,
    config: BlackboardPluginConfig,
    evidence_review_footer: bool,
    fallback_store: Arc<dyn BlackboardStore>,
    ledger_options: BlackboardLedgerOptions,
    ledger_mutex: Arc<AsyncMutex<()>>,
    cancel_listeners: Arc<StdMutex<CancelListeners>>,
    wave_verified_facts: Arc<StdMutex<HashMap<SessionId, usize>>>,
    pending_synthesis_footer: Arc<StdMutex<HashMap<SessionId, usize>>>,
}

impl StateBlackboardPlugin {
    pub fn new(config: BlackboardPluginConfig, fallback_store: Arc<dyn BlackboardStore>) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "state_blackboard".to_owned(),
                version: "0.4.0".to_owned(),
                durability: Durability::Substrate,
                description: "Keyed semantic collaborative blackboard (Constraints, InterfaceContracts, AcceptedDecisions, OpenConflicts, Artifacts) with supersede archival & intent locks.".to_owned(),
            },
            config,
            evidence_review_footer: false,
            fallback_store,
            ledger_options: BlackboardLedgerOptions::default(),
            ledger_mutex: Arc::new(AsyncMutex::new(())),
            cancel_listeners: Arc::new(StdMutex::new(CancelListeners::default())),
            wave_verified_facts: Arc::new(StdMutex::new(HashMap::new())),
            pending_synthesis_footer: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn with_evidence_review_footer(mut self) -> Self {
        self.evidence_review_footer = true;
        self
    }

    fn synthesis_footer(&self, facts: usize) -> String {
        if self.evidence_review_footer {
            format!("[Blackboard +{facts} verified facts: review how the new evidence affects earlier findings.]")
        } else {
            format!("[Blackboard +{facts} updated facts: reconcile active contracts and decisions.]")
        }
    }

    pub fn record_verified_fact_signal(&self, session_id: &SessionId, delta: usize) {
        if delta == 0 {
            return;
        }
        if let Ok(mut guard) = self.wave_verified_facts.lock() {
            *guard.entry(session_id.clone()).or_insert(0) += delta;
        }
    }

    pub fn pending_synthesis_fact_count(&self, session_id: &SessionId) -> usize {
        self.pending_synthesis_footer
            .lock()
            .ok()
            .and_then(|g| g.get(session_id).copied())
            .unwrap_or(0)
    }

    pub async fn write_slot(
        &self,
        store: &dyn BlackboardStore,
        req: SlotWriteRequest,
    ) -> CoreResult<SlotWriteOutcome> {
        write_slot_entry(store, req).await
    }

    pub fn with_ledger_options(mut self, options: BlackboardLedgerOptions) -> Self {
        self.ledger_options = options;
        self
    }

    pub fn with_verified_deliverable_cancel_token(self, token: CancellationToken) -> Self {
        self.register_verified_deliverable_cancel_token(token);
        self
    }

    pub fn register_verified_deliverable_cancel_token(&self, token: CancellationToken) {
        if let Ok(mut guard) = self.cancel_listeners.lock() {
            guard.tokens.push(token);
        }
    }

    pub fn with_verified_deliverable_watch(self, tx: watch::Sender<bool>) -> Self {
        self.register_verified_deliverable_watch(tx);
        self
    }

    pub fn register_verified_deliverable_watch(&self, tx: watch::Sender<bool>) {
        if let Ok(mut guard) = self.cancel_listeners.lock() {
            guard.watches.push(tx);
        }
    }

    pub fn config(&self) -> &BlackboardPluginConfig {
        &self.config
    }

    pub fn ledger_options(&self) -> &BlackboardLedgerOptions {
        &self.ledger_options
    }

    pub async fn check_attempt_allowed(
        &self,
        store: &dyn BlackboardStore,
        target: &str,
        vector: &str,
        input_scope_hash: &str,
    ) -> CoreResult<AttemptGateDecision> {
        check_attempt_gate(store, target, vector, input_scope_hash).await
    }

    pub async fn record_attempt(
        &self,
        store: &dyn BlackboardStore,
        event_log: &dyn EventLog,
        req: AttemptWriteRequest,
    ) -> CoreResult<AttemptWriteOutcome> {
        record_attempt_with_options(
            store,
            Some(event_log),
            &self.ledger_options,
            &self.ledger_mutex,
            req,
        )
        .await
    }

    pub async fn record_fact(
        &self,
        store: &dyn BlackboardStore,
        key: &str,
        target: Option<&str>,
        value: Value,
        from_facts: Vec<String>,
        author: AgentId,
    ) -> CoreResult<FactWriteOutcome> {
        record_fact_inner(
            store,
            &self.ledger_options,
            &self.ledger_mutex,
            FactWriteInput {
                key,
                target,
                value,
                from_facts,
                author,
            },
        )
        .await
    }

    pub async fn record_deliverable(
        &self,
        store: &dyn BlackboardStore,
        req: DeliverableWriteRequest,
    ) -> CoreResult<(DeliverableRecord, bool)> {
        record_deliverable_inner(store, &self.ledger_mutex, req).await
    }

    pub async fn verify_deliverable_with_event(
        &self,
        store: &dyn BlackboardStore,
        event_log: &dyn EventLog,
        deliverable_id: &str,
        verification_event_id: &str,
    ) -> CoreResult<DeliverableRecord> {
        verify_deliverable_with_event_inner(
            store,
            event_log,
            &self.ledger_mutex,
            &self.cancel_listeners,
            deliverable_id,
            verification_event_id,
        )
        .await
    }

    pub async fn verify_deliverable_with_command(
        &self,
        store: &dyn BlackboardStore,
        deliverable_id: &str,
        cmd: &VerifierCommand,
        work_dir: &Path,
        sandbox: Option<&Arc<dyn SandboxProvider>>,
        sandbox_handle: Option<&SandboxHandle>,
    ) -> CoreResult<DeliverableRecord> {
        verify_deliverable_with_command_inner(
            store,
            &self.ledger_mutex,
            &self.cancel_listeners,
            CommandVerifyTarget {
                deliverable_id,
                cmd,
                work_dir,
                sandbox,
                sandbox_handle,
            },
        )
        .await
    }

    pub async fn snapshot(&self, store: &dyn BlackboardStore) -> CoreResult<Blackboard> {
        build_blackboard_snapshot(store).await
    }
}

impl Default for StateBlackboardPlugin {
    fn default() -> Self {
        Self::new(
            BlackboardPluginConfig::default(),
            Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        )
    }
}

#[async_trait]
impl StopGateProvider for StateBlackboardPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn check_stop_gate(&self, ctx: &PluginContext) -> CoreResult<StopDecision> {
        if !self.config.block_on_open_conflicts {
            return Ok(StopDecision::Allow);
        }
        let critical = list_critical_open_conflicts(ctx.blackboard.as_ref()).await?;
        if critical.is_empty() {
            return Ok(StopDecision::Allow);
        }
        let keys: Vec<String> = critical.iter().take(5).map(|c| c.key.clone()).collect();
        Ok(StopDecision::Block {
            reason: format!(
                "M04 blackboard has {} unresolved critical open_conflicts slot(s): {}",
                critical.len(),
                keys.join(", ")
            ),
            remaining_high_priority: critical.len(),
        })
    }
}

#[async_trait]
impl DigestAnchorProvider for StateBlackboardPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn render_digest_anchor(&self, ctx: &PluginContext) -> CoreResult<Option<String>> {
        Ok(render_m04_digest_anchor(ctx.blackboard.as_ref())
            .await?
            .map(|anchor| sanitize_prompt_multiline(&anchor)))
    }
}

fn is_prompt_delimiter_tag(tag_lower: &str) -> bool {
    matches!(
        tag_lower,
        "authoritative_state"
            | "blackboard"
            | "shared_blackboard"
            | "blackboard_projection"
            | "digest_anchor"
            | "system"
            | "system_prompt"
            | "instructions"
            | "tool_result"
            | "tool_output"
            | "context"
            | "frontier"
    ) || tag_lower.starts_with("frontier_")
}

/// Render-time neutralization of prompt closing-delimiter tags (e.g. `</authoritative_state>`,
/// `</blackboard>`, `</frontier_...>`). Stored entries are never mutated; only projected text
/// is sanitized.
pub fn neutralize_prompt_closing_tags(input: &str) -> String {
    if !input.contains("</") {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 8);
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 2 <= bytes.len() && bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let name_start = j;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            let name_end = j;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if name_end > name_start && j < bytes.len() && bytes[j] == b'>' {
                let tag_lower = input[name_start..name_end].to_ascii_lowercase();
                if is_prompt_delimiter_tag(&tag_lower) {
                    out.push_str("<\\/");
                    i += 2;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Render-time single-line sanitization for prompt projections: neutralizes closing delimiter
/// tags, flattens `\r`/`\n`/`\t` to spaces, and strips remaining ASCII control characters.
pub fn sanitize_prompt_inline(input: &str) -> String {
    let neutralized = neutralize_prompt_closing_tags(input);
    let mut out = String::with_capacity(neutralized.len());
    let mut prev_space = false;
    for ch in neutralized.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if ch.is_ascii_control() {
            continue;
        } else {
            out.push(ch);
            prev_space = ch == ' ';
        }
    }
    out.trim().to_owned()
}

/// Render-time multiline sanitization for prompt blocks: neutralizes closing delimiter tags
/// and strips ASCII control characters other than `\n` and `\t`.
pub fn sanitize_prompt_multiline(input: &str) -> String {
    let neutralized = neutralize_prompt_closing_tags(input);
    neutralized
        .chars()
        .filter(|&ch| !ch.is_ascii_control() || ch == '\n' || ch == '\t')
        .collect()
}

/// Detects the backward-compatible `{"summary": "...", "doc": ...}` convention on a
/// `BlackboardEntry.value`, returning `(summary, has_detail)`.
pub fn extract_entry_summary_and_detail(value: &Value) -> Option<(&str, bool)> {
    let map = value.as_object()?;
    let summary = map
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let has_doc = map.get("doc").is_some_and(|v| match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        _ => true,
    });
    let has_other_detail = map.iter().any(|(k, v)| {
        !matches!(k.as_str(), "summary" | "doc" | "status" | "from_facts" | "target")
            && match v {
                Value::Null => false,
                Value::String(s) => !s.trim().is_empty(),
                Value::Array(arr) => !arr.is_empty(),
                Value::Object(obj) => !obj.is_empty(),
                _ => true,
            }
    });
    Some((summary, has_doc || has_other_detail))
}

fn truncate_inline_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

/// Projects a blackboard entry value for prompt/snapshot rendering:
/// - When `value` is a JSON object with non-empty `"summary"`, renders the sanitized summary
///   and appends `[detail: bb_read("<key>")]` whenever `"doc"` or extra detail fields exist.
/// - Otherwise renders the sanitized compact JSON representation as before.
pub fn project_value_for_prompt(key: &str, value: &Value, max_chars: usize) -> String {
    if let Some((raw_summary, has_detail)) = extract_entry_summary_and_detail(value) {
        let clean_summary = sanitize_prompt_inline(raw_summary);
        if has_detail {
            let escaped_key = sanitize_prompt_inline(key).replace('"', "\\\"");
            let pointer = format!(" [detail: bb_read(\"{escaped_key}\")]");
            let summary_budget = max_chars.saturating_sub(pointer.chars().count()).max(32);
            let clipped = truncate_inline_chars(&clean_summary, summary_budget);
            return format!("{clipped}{pointer}");
        }
        return truncate_inline_chars(&clean_summary, max_chars);
    }
    let val_str = serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned());
    let clean = sanitize_prompt_inline(&val_str);
    truncate_chars_safe(&clean, max_chars)
}

fn truncate_chars_safe(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n... [projection truncated]")
    } else {
        prefix
    }
}

fn format_entry_line(entry: &BlackboardEntry) -> String {
    let key = sanitize_prompt_inline(&entry.key);
    let author = sanitize_prompt_inline(entry.author.as_str());
    let summary = project_value_for_prompt(&entry.key, &entry.value, 240);
    format!(
        "- {} ({}, v{}, by {}): {}",
        key,
        kind_to_str(entry.kind),
        entry.version,
        author,
        summary
    )
}

async fn emit_bb_mutation(
    ctx: &PluginContext,
    op: BlackboardOp,
    key: String,
    layer: BlackboardLayer,
) -> CoreResult<()> {
    ctx.session
        .append_event(EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ctx.executor_kind.clone(),
            EventPayload::BlackboardMutation {
                op,
                key,
                layer,
                author: ctx.agent_id.clone(),
            },
        ))
        .await?;
    Ok(())
}

#[async_trait]
impl HarnessPlugin for StateBlackboardPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let s = Arc::clone(&self.fallback_store);
        let mut list: Vec<Arc<dyn Tool>> = vec![
            Arc::new(BbReadTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbWriteTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbDeleteTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbListTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbClaimTool {
                store: Arc::clone(&s),
                default_lease_secs: self.config.default_lease_secs,
            }),
            Arc::new(BbReleaseTool {
                store: Arc::clone(&s),
            }),
        ];
        if self.ledger_options.expose_ledger_tools {
            list.push(Arc::new(BbRecordAttemptTool {
                store: Arc::clone(&s),
                options: self.ledger_options.clone(),
                ledger_mutex: Arc::clone(&self.ledger_mutex),
            }));
            list.push(Arc::new(BbRecordFactTool {
                store: Arc::clone(&s),
                options: self.ledger_options.clone(),
                ledger_mutex: Arc::clone(&self.ledger_mutex),
            }));
            list.push(Arc::new(BbRecordDeliverableTool {
                store: Arc::clone(&s),
                ledger_mutex: Arc::clone(&self.ledger_mutex),
            }));
            list.push(Arc::new(BbExportDagHtmlTool { store: s }));
        }
        list
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if self.config.auto_project_layers.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let project_core = self
            .config
            .auto_project_layers
            .contains(&BlackboardLayer::Core);
        let project_working = self
            .config
            .auto_project_layers
            .contains(&BlackboardLayer::Working);
        let project_archive = self
            .config
            .auto_project_layers
            .contains(&BlackboardLayer::Archive);

        let active_slots = list_active_slots(ctx.blackboard.as_ref()).await?;

        let mut core = if project_core && self.config.core_top_k > 0 {
            ctx.blackboard
                .list(BlackboardQuery {
                    layer: Some(BlackboardLayer::Core),
                    kind: None,
                    prefix: None,
                    top_k: self.config.core_top_k,
                })
                .await?
        } else {
            Vec::new()
        };
        core.retain(|e| !is_entry_inactive(e) && !e.key.starts_with(SLOT_KEY_PREFIX));

        let mut working = if project_working && self.config.working_top_k > 0 {
            ctx.blackboard
                .list(BlackboardQuery {
                    layer: Some(BlackboardLayer::Working),
                    kind: None,
                    prefix: None,
                    top_k: self.config.working_top_k,
                })
                .await?
        } else {
            Vec::new()
        };
        working.retain(|e| !is_entry_inactive(e) && !e.key.starts_with(SLOT_KEY_PREFIX));

        let archive = if project_archive && self.config.archive_top_k > 0 {
            ctx.blackboard
                .list(BlackboardQuery {
                    layer: Some(BlackboardLayer::Archive),
                    kind: None,
                    prefix: None,
                    top_k: self.config.archive_top_k,
                })
                .await?
        } else {
            Vec::new()
        };

        let intents = if self.config.intents_top_k > 0 {
            let mut items = ctx.blackboard.list_intents().await?;
            items.truncate(self.config.intents_top_k);
            items
        } else {
            Vec::new()
        };

        let pending_facts = self
            .pending_synthesis_footer
            .lock()
            .ok()
            .and_then(|mut g| g.remove(&ctx.session_id))
            .unwrap_or(0);
        let pending_facts = if self.evidence_review_footer {
            pending_facts.saturating_add(
                self.wave_verified_facts
                    .lock()
                    .ok()
                    .and_then(|current| current.get(&ctx.session_id).copied())
                    .unwrap_or(0),
            )
        } else {
            pending_facts
        };

        if active_slots.is_empty()
            && core.is_empty()
            && working.is_empty()
            && archive.is_empty()
            && intents.is_empty()
        {
            if pending_facts > 0 {
                let footer = self.synthesis_footer(pending_facts);
                attach_dynamic_tail(model_ctx.messages, &footer);
            }
            return Ok(HookDecision::Continue);
        }

        let mut blocks = vec!["[Shared Blackboard Projection]".to_owned()];
        if !active_slots.is_empty() {
            let mut lines = vec!["[Active Semantic Slots]".to_owned()];
            for rec in &active_slots {
                let crit = if rec.critical { " [CRITICAL]" } else { "" };
                let rendered_val = project_value_for_prompt(&rec.storage_key, &rec.value, 220);
                lines.push(format!(
                    "- [{}]{} {} (by {}): {}",
                    rec.slot.as_str(),
                    crit,
                    sanitize_prompt_inline(&rec.key),
                    sanitize_prompt_inline(rec.author.as_str()),
                    rendered_val
                ));
            }
            blocks.push(lines.join("\n"));
        }
        if !core.is_empty() {
            let mut lines = vec!["[Core]".to_owned()];
            lines.extend(core.iter().map(format_entry_line));
            blocks.push(lines.join("\n"));
        }
        if !working.is_empty() {
            let mut lines = vec!["[Working]".to_owned()];
            lines.extend(working.iter().map(format_entry_line));
            blocks.push(lines.join("\n"));
        }
        if !archive.is_empty() {
            let mut lines = vec!["[Archive]".to_owned()];
            lines.extend(archive.iter().map(format_entry_line));
            blocks.push(lines.join("\n"));
        }
        if !intents.is_empty() {
            let mut lines = vec!["[Active Intent Locks]".to_owned()];
            for claim in &intents {
                let note = sanitize_prompt_inline(claim.note.as_deref().unwrap_or(""));
                lines.push(format!(
                    "- {} locked by {} (lease={}s) {}",
                    sanitize_prompt_inline(&claim.key),
                    sanitize_prompt_inline(claim.owner.as_str()),
                    claim.lease_secs,
                    note
                ));
            }
            blocks.push(lines.join("\n"));
        }

        let sanitized_body = sanitize_prompt_multiline(&blocks.join("\n\n"));
        let mut rendered =
            truncate_chars_safe(&sanitized_body, self.config.max_projection_chars);
        if pending_facts > 0 {
            let footer = self.synthesis_footer(pending_facts);
            if !rendered.contains(&footer) {
                rendered.push('\n');
                rendered.push_str(&footer);
            }
        }
        model_ctx.messages.push(ChatMessage::user(rendered));
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        match call.name.as_str() {
            "bb_read" => exec_bb_read(ctx.blackboard.as_ref(), &call.arguments).await,
            "bb_list" => exec_bb_list(ctx.blackboard.as_ref(), &call.arguments).await,
            "bb_write" => {
                let is_fact_write = call
                    .arguments
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| k.eq_ignore_ascii_case("fact"));
                let (out, mutation) = exec_bb_write_with_ledger(
                    ctx.blackboard.as_ref(),
                    ctx.event_log.as_ref(),
                    &self.ledger_options,
                    &self.ledger_mutex,
                    &call.arguments,
                    &ctx.agent_id,
                )
                .await?;
                if let Some((key, layer)) = mutation {
                    if is_fact_write && !out.is_error {
                        self.record_verified_fact_signal(&ctx.session_id, 1);
                    }
                    emit_bb_mutation(ctx, BlackboardOp::Write, key, layer).await?;
                }
                Ok(out)
            }
            "bb_delete" => {
                let (out, deleted_key) =
                    exec_bb_delete(ctx.blackboard.as_ref(), &call.arguments, &ctx.agent_id).await?;
                if let Some(key) = deleted_key {
                    emit_bb_mutation(ctx, BlackboardOp::Delete, key, BlackboardLayer::Working)
                        .await?;
                }
                Ok(out)
            }
            "bb_claim" => {
                let (out, claimed_key) = exec_bb_claim(
                    ctx.blackboard.as_ref(),
                    &call.arguments,
                    &ctx.agent_id,
                    self.config.default_lease_secs,
                )
                .await?;
                if let Some(key) = claimed_key {
                    emit_bb_mutation(ctx, BlackboardOp::ClaimIntent, key, BlackboardLayer::Working)
                        .await?;
                }
                Ok(out)
            }
            "bb_release" => {
                let (out, released_key) =
                    exec_bb_release(ctx.blackboard.as_ref(), &call.arguments, &ctx.agent_id)
                        .await?;
                if let Some(key) = released_key {
                    emit_bb_mutation(
                        ctx,
                        BlackboardOp::ReleaseIntent,
                        key,
                        BlackboardLayer::Working,
                    )
                    .await?;
                }
                Ok(out)
            }
            "bb_record_attempt" => {
                let req = parse_attempt_request_from_args(
                    &call.arguments,
                    None,
                    ctx.agent_id.clone(),
                )?;
                let outcome = self
                    .record_attempt(ctx.blackboard.as_ref(), ctx.event_log.as_ref(), req)
                    .await?;
                let rendered = serde_json::to_string_pretty(&outcome)?;
                if outcome.deduplicated_or_blocked {
                    return Ok(ToolOutput::err(rendered).with_metadata("blocked", json!(true)));
                }
                emit_bb_mutation(
                    ctx,
                    BlackboardOp::Write,
                    format!("{ATTEMPT_KEY_PREFIX}{}", outcome.record.id),
                    BlackboardLayer::Working,
                )
                .await?;
                Ok(ToolOutput::ok(rendered))
            }
            "bb_record_fact" => {
                let key = call
                    .arguments
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::tool("bb_record_fact", "missing string 'key'"))?;
                let target = call.arguments.get("target").and_then(Value::as_str);
                let value = call.arguments.get("value").cloned().unwrap_or(Value::Null);
                let from_facts = call
                    .arguments
                    .get("from_facts")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let supersedes: Vec<String> = call
                    .arguments
                    .get("supersedes")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let res = self
                    .record_fact(
                        ctx.blackboard.as_ref(),
                        key,
                        target,
                        value,
                        from_facts,
                        ctx.agent_id.clone(),
                    )
                    .await?;
                for old_key in &supersedes {
                    let _ = archive_superseded_entry(
                        ctx.blackboard.as_ref(),
                        old_key,
                        None,
                        key,
                        &ctx.agent_id,
                    )
                    .await?;
                }
                self.record_verified_fact_signal(&ctx.session_id, 1);
                emit_bb_mutation(
                    ctx,
                    BlackboardOp::Write,
                    key.to_owned(),
                    BlackboardLayer::Core,
                )
                .await?;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
            }
            "bb_record_deliverable" => {
                let req = parse_deliverable_request_from_args(
                    &call.arguments,
                    None,
                    ctx.agent_id.clone(),
                )?;
                let (rec, dedup) = self
                    .record_deliverable(ctx.blackboard.as_ref(), req)
                    .await?;
                let rec = try_auto_verify_deliverable_from_event_log(
                    ctx.blackboard.as_ref(),
                    ctx.event_log.as_ref(),
                    &self.ledger_mutex,
                    &self.cancel_listeners,
                    rec,
                )
                .await?;
                if !dedup {
                    emit_bb_mutation(
                        ctx,
                        BlackboardOp::Write,
                        format!("{DELIVERABLE_KEY_PREFIX}{}", rec.id),
                        BlackboardLayer::Core,
                    )
                    .await?;
                }
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&json!({
                    "deliverable": rec,
                    "deduplicated": dedup,
                }))?))
            }
            "bb_export_dag_html" => {
                let board = build_blackboard_snapshot(ctx.blackboard.as_ref()).await?;
                Ok(ToolOutput::ok(export_dag_html(&board)))
            }
            _ => next.call(call).await,
        }
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let wave_facts = self
            .wave_verified_facts
            .lock()
            .ok()
            .and_then(|mut g| g.remove(&ctx.session_id))
            .unwrap_or(0);
        if wave_facts > 0 {
            if let Ok(mut pending) = self.pending_synthesis_footer.lock() {
                *pending.entry(ctx.session_id.clone()).or_insert(0) += wave_facts;
            }
            let note = self.synthesis_footer(wave_facts);
            if !outcome.final_output.contains(&note) {
                if !outcome.final_output.is_empty() {
                    outcome.final_output.push('\n');
                }
                outcome.final_output.push_str(&note);
            }
        }
        Ok(())
    }
}

fn attach_dynamic_tail(messages: &mut Vec<ChatMessage>, tail: &str) {
    if let Some(last) = messages.last_mut()
        && matches!(last.role, Role::User | Role::Tool)
    {
        if !last.content.contains(tail) {
            if !last.content.is_empty() {
                last.content.push('\n');
            }
            last.content.push_str(tail);
        }
    } else {
        messages.push(ChatMessage::user(tail.to_owned()));
    }
}
