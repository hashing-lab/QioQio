pub mod dag_html;
pub mod deliverables;
pub mod frontier;
pub mod frontier_sink;
pub mod governance;
pub mod ledger;
pub mod store_jsonl;
pub mod store_sqlite;
pub mod tools;
pub mod tools_ledger;
pub mod tools_plan;
pub mod tools_schedule;
pub mod tools_todo;
pub mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_plugin;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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

pub use dag_html::export_dag_html;
pub use deliverables::{build_blackboard_snapshot, load_deliverables};
pub use frontier::{
    DECOY_FLOOR, DEFAULT_CIRCUIT_BREAKER_STRIKES, DEFAULT_MAX_ENV_ERROR_RETRIES, DEFAULT_PRIORITY,
    FRONTIER_CELL_PREFIX, FrontierCell, FrontierCellState, FrontierCellUpdate, FrontierMatrix,
    FrontierSummary, FrontierTrust, FrontierUpdateKind, FrontierUpdateResult, INFERRED_PRIORITY,
    derive_path_prefix, frontier_cell_key, is_credential_or_pivot_fact, load_frontier_summary,
};
pub use frontier_sink::{
    DEFAULT_SINK_DIMENSIONS, FRONTIER_SINK_ENV_VAR, FrontierSinkRecord, FrontierSinkReport,
    FrontierUpsertTool, MAX_SINK_RECORDS_PER_CALL, ingest_frontier_records,
    ingest_frontier_sink_delta,
};
pub use governance::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, AssetStatus, ISOMORPHIC_DAMPING_FACTOR,
    ISOMORPHIC_DAMPING_THRESHOLD, PREFIX_DAMPING_KEY_PREFIX, PrefixDampingRecord,
    asset_lease_storage_key, format_synthesis_footer, invalidate_assets_from_tool_output,
    is_entry_stale, load_active_assets, load_prefix_damping_map, mark_asset_stale,
    observe_prefix_response, prefix_damping_storage_key, register_asset_lease, supersede_entries,
};
pub use tools_plan::{TASK_PLAN_BLACKBOARD_KEY, UpdatePlanTool};
pub use tools_schedule::ScheduleTool;
pub use tools_todo::{
    SessionTodoItem, SessionTodoList, SessionTodoStatus, TODOS_FILE_NAME, TodoTool,
    read_session_todos_file, save_session_todos_file, sync_plan_steps_to_session_todos,
};
pub use ledger::{
    VerifiedEvidenceSnapshot, check_attempt_gate, load_attempts, verify_evidence_event,
};
pub use store_jsonl::{JsonlGitConfig, JsonlGitStore};
pub use store_sqlite::SqliteWalStore;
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
    lease_invalidation_enabled: AtomicBool,
    evidence_review_footer: bool,
    fallback_store: Arc<dyn BlackboardStore>,
    ledger_options: BlackboardLedgerOptions,
    ledger_mutex: Arc<AsyncMutex<()>>,
    cancel_listeners: Arc<StdMutex<CancelListeners>>,
    wave_verified_facts: Arc<StdMutex<HashMap<SessionId, usize>>>,
    pending_synthesis_footer: Arc<StdMutex<HashMap<SessionId, usize>>>,
    sink_cursors: Arc<StdMutex<HashMap<PathBuf, u64>>>,
}

impl StateBlackboardPlugin {
    pub fn new(config: BlackboardPluginConfig, fallback_store: Arc<dyn BlackboardStore>) -> Self {
        let lease_invalidation_enabled = AtomicBool::new(config.enable_lease_invalidation);
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "state_blackboard".to_owned(),
                version: "0.3.0".to_owned(),
                durability: Durability::Substrate,
                description: "Tiered Core/Working/Archive blackboard projection, 2-D FrontierMatrix, 3-strike circuit breaker, lease invalidation, causal DAG & Record-Before-Report.".to_owned(),
            },
            config,
            lease_invalidation_enabled,
            evidence_review_footer: false,
            fallback_store,
            ledger_options: BlackboardLedgerOptions::default(),
            ledger_mutex: Arc::new(AsyncMutex::new(())),
            cancel_listeners: Arc::new(StdMutex::new(CancelListeners::default())),
            wave_verified_facts: Arc::new(StdMutex::new(HashMap::new())),
            pending_synthesis_footer: Arc::new(StdMutex::new(HashMap::new())),
            sink_cursors: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn set_lease_invalidation_enabled(&self, enabled: bool) {
        self.lease_invalidation_enabled
            .store(enabled, Ordering::Relaxed);
    }

    pub fn with_evidence_review_footer(mut self) -> Self {
        self.evidence_review_footer = true;
        self
    }

    fn synthesis_footer(&self, facts: usize) -> String {
        if self.evidence_review_footer {
            format!("[Blackboard +{facts} verified facts: review how the new evidence affects earlier findings.]")
        } else {
            format_synthesis_footer(facts)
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

    pub async fn record_frontier_result(
        &self,
        store: &dyn BlackboardStore,
        event_log: Option<&dyn EventLog>,
        update: FrontierCellUpdate,
    ) -> CoreResult<FrontierUpdateResult> {
        let strikes = self.config.circuit_breaker_strikes.max(1);
        FrontierMatrix::record_cell_result(store, event_log, update, strikes).await
    }

    pub async fn frontier_summary(&self, store: &dyn BlackboardStore) -> CoreResult<FrontierSummary> {
        FrontierMatrix::summary(store).await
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

fn truncate_chars_safe(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n... [projection truncated]")
    } else {
        prefix
    }
}

fn is_undamped_prefix_stats(entry: &BlackboardEntry) -> bool {
    if !entry.key.starts_with(PREFIX_DAMPING_KEY_PREFIX) {
        return false;
    }
    serde_json::from_value::<PrefixDampingRecord>(entry.value.clone())
        .is_ok_and(|rec| !rec.damped)
}

fn format_frontier_state_label(state: &FrontierCellState) -> String {
    match state {
        FrontierCellState::Uncovered => "uncovered".to_owned(),
        FrontierCellState::InProgress { .. } => "in_progress".to_owned(),
        FrontierCellState::Verified { .. } => "verified".to_owned(),
        FrontierCellState::HardClosed { .. } => "hard_closed".to_owned(),
        FrontierCellState::ScopedTried { scopes, attempts, .. } => {
            if scopes.is_empty() {
                format!("scoped_tried({attempts})")
            } else {
                let s: Vec<&str> = scopes.iter().map(String::as_str).collect();
                format!("scoped_tried({};{})", s.join(","), attempts)
            }
        }
        FrontierCellState::EnvError { retries, .. } => format!("env_error({retries})"),
        FrontierCellState::ReopenCandidate { reason, .. } => {
            format!("reopen({})", truncate_chars_safe(reason, 48))
        }
    }
}

fn format_entry_line(entry: &BlackboardEntry) -> String {
    if entry.key.starts_with(FRONTIER_CELL_PREFIX)
        && let Ok(cell) = serde_json::from_value::<FrontierCell>(entry.value.clone())
    {
        let mut flags = Vec::new();
        if cell.is_decoy_candidate {
            flags.push("decoy");
        }
        if cell.circuit_broken {
            flags.push("circuit_broken");
        }
        let flag_suffix = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(","))
        };
        let note_suffix = cell
            .notes
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(|n| format!(" — {}", truncate_chars_safe(n.trim(), 80)))
            .unwrap_or_default();
        return format!(
            "- frontier: {} [{}] state={} prio={:.2}{}{}",
            cell.surface_key,
            cell.dimension,
            format_frontier_state_label(&cell.state),
            cell.base_priority,
            flag_suffix,
            note_suffix
        );
    }
    if entry.key.starts_with(ASSET_LEASE_KEY_PREFIX)
        && let Ok(asset) = serde_json::from_value::<AssetLeaseRecord>(entry.value.clone())
    {
        return format!(
            "- asset[{}]: {} = {} ({:?})",
            asset.kind, asset.id, asset.handle, asset.status
        );
    }
    if entry.key.starts_with(PREFIX_DAMPING_KEY_PREFIX)
        && let Ok(rec) = serde_json::from_value::<PrefixDampingRecord>(entry.value.clone())
    {
        return format!(
            "- prefix_damped: {} (repeats={}, weight={:.2}x)",
            rec.path_prefix, rec.consecutive_identical_count, rec.weight_multiplier
        );
    }
    let val_str = serde_json::to_string(&entry.value).unwrap_or_else(|_| "null".to_owned());
    let summary = truncate_chars_safe(&val_str, 240);
    format!(
        "- {} ({}, v{}, by {}): {}",
        entry.key,
        kind_to_str(entry.kind),
        entry.version,
        entry.author.as_str(),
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
            list.push(Arc::new(BbExportDagHtmlTool {
                store: Arc::clone(&s),
            }));
        }
        if self.config.enable_frontier_matrix {
            list.push(Arc::new(FrontierUpsertTool { store: s }));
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
        core.retain(|e| !is_entry_stale(e));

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
        working.retain(|e| !is_entry_stale(e) && !is_undamped_prefix_stats(e));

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
                self.wave_verified_facts.lock().ok()
                    .and_then(|current| current.get(&ctx.session_id).copied())
                    .unwrap_or(0),
            )
        } else {
            pending_facts
        };

        if core.is_empty() && working.is_empty() && archive.is_empty() && intents.is_empty() {
            if pending_facts > 0 {
                let footer = self.synthesis_footer(pending_facts);
                attach_dynamic_tail(model_ctx.messages, &footer);
            }
            return Ok(HookDecision::Continue);
        }

        let mut blocks = vec!["[Shared Blackboard Projection]".to_owned()];
        if self.config.enable_frontier_matrix {
            let dispatchable = working
                .iter()
                .filter(|e| e.key.starts_with(FRONTIER_CELL_PREFIX))
                .filter_map(|e| serde_json::from_value::<FrontierCell>(e.value.clone()).ok())
                .filter(|c| !c.is_decoy_candidate && !c.circuit_broken && c.state.is_dispatchable())
                .count();
            if dispatchable > 0 {
                blocks.push(format!(
                    "[Frontier Status] {dispatchable} high-priority uncovered/reopenable cell(s); call `pump_frontier_wave` for parallel probes or `bb_record_fact` / `bb_record_deliverable` to commit verified findings."
                ));
            }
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
                let note = claim.note.as_deref().unwrap_or("");
                lines.push(format!(
                    "- {} locked by {} (lease={}s) {}",
                    claim.key,
                    claim.owner.as_str(),
                    claim.lease_secs,
                    note
                ));
            }
            blocks.push(lines.join("\n"));
        }

        let mut rendered =
            truncate_chars_safe(&blocks.join("\n\n"), self.config.max_projection_chars);
        if pending_facts > 0 {
            let footer = self.synthesis_footer(pending_facts);
            if !rendered.contains(&footer) {
                rendered.push('\n');
                rendered.push_str(&footer);
            }
        }
        // Append dynamic blackboard projection at the tail (never insert at index 0)
        // so blackboard / FrontierMatrix mutations do not invalidate earlier KV-cache prefixes.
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
                let evidence_ev_id = call
                    .arguments
                    .get("evidence_event_id")
                    .and_then(Value::as_str);
                let cred_or_pivot = is_credential_or_pivot_fact(key, &value);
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
                if !supersedes.is_empty() {
                    let _ = supersede_entries(
                        ctx.blackboard.as_ref(),
                        &supersedes,
                        key,
                        evidence_ev_id,
                        &ctx.agent_id,
                    )
                    .await?;
                }
                if self.ledger_options.reopen_scoped_on_new_fact {
                    let _ = FrontierMatrix::reopen_on_verified_fact(
                        ctx.blackboard.as_ref(),
                        key,
                        target,
                        cred_or_pivot,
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
            "frontier_upsert" => {
                let records = frontier_sink::parse_frontier_upsert_args(&call.arguments)?;
                let report = ingest_frontier_records(
                    ctx.blackboard.as_ref(),
                    &records,
                    DEFAULT_SINK_DIMENSIONS,
                    Some(call.call_id.as_str()),
                    &ctx.agent_id,
                )
                .await?;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?))
            }
            _ => {
                let call_id = call.call_id.clone();
                let cmd_hint = call
                    .arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut out = next.call(call).await?;
                if self.lease_invalidation_enabled.load(Ordering::Relaxed) {
                    let stale = invalidate_assets_from_tool_output(
                        ctx.blackboard.as_ref(),
                        &cmd_hint,
                        &out.content,
                        None,
                        &ctx.agent_id,
                    )
                    .await?;
                    if !stale.is_empty() {
                        out.metadata
                            .insert("m04_invalidated_assets".to_owned(), json!(stale));
                    }
                }
                if self.config.enable_frontier_matrix
                    && let Some(sink_path) = _tool_ctx.env.get(FRONTIER_SINK_ENV_VAR)
                {
                    let report = ingest_frontier_sink_delta(
                        ctx.blackboard.as_ref(),
                        Path::new(sink_path),
                        &self.sink_cursors,
                        DEFAULT_SINK_DIMENSIONS,
                        Some(call_id.as_str()),
                        &ctx.agent_id,
                    )
                    .await?;
                    if report.cells_created > 0 || report.cells_updated > 0 {
                        out.metadata.insert(
                            "m04_frontier_sink_created".to_owned(),
                            json!(report.cells_created),
                        );
                        out.metadata.insert(
                            "m04_frontier_sink_updated".to_owned(),
                            json!(report.cells_updated),
                        );
                    }
                }
                Ok(out)
            }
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
