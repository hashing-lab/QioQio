pub mod dag_html;
pub mod deliverables;
pub mod ledger;
pub mod store_jsonl;
pub mod store_sqlite;
pub mod tools;
pub mod tools_ledger;
pub mod tools_plan;
pub mod tools_schedule;
pub mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_plugin;

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardLayer, BlackboardOp, BlackboardQuery, BlackboardStore,
    ChatMessage, CoreError, CoreResult, Durability, EventEnvelope, EventLog, EventPayload,
    HarnessPlugin, HookDecision, ModelHookContext, PluginContext, PluginMetadata, SandboxHandle,
    SandboxProvider, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_util::sync::CancellationToken;

use crate::m07_deterministic_verifier::VerifierCommand;

pub use dag_html::export_dag_html;
pub use deliverables::{build_blackboard_snapshot, load_deliverables};
pub use tools_plan::{TASK_PLAN_BLACKBOARD_KEY, UpdatePlanTool};
pub use tools_schedule::ScheduleTool;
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
    verify_deliverable_with_command_inner, verify_deliverable_with_event_inner,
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
    fallback_store: Arc<dyn BlackboardStore>,
    ledger_options: BlackboardLedgerOptions,
    ledger_mutex: Arc<AsyncMutex<()>>,
    cancel_listeners: Arc<StdMutex<CancelListeners>>,
}

impl StateBlackboardPlugin {
    pub fn new(config: BlackboardPluginConfig, fallback_store: Arc<dyn BlackboardStore>) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "state_blackboard".to_owned(),
                version: "0.2.0".to_owned(),
                durability: Durability::Substrate,
                description: "Tiered Core/Working/Archive blackboard projection, JsonlGitStore & SqliteWalStore backends, 3-grade evidence ledger, causal DAG & Record-Before-Report.".to_owned(),
            },
            config,
            fallback_store,
            ledger_options: BlackboardLedgerOptions::default(),
            ledger_mutex: Arc::new(AsyncMutex::new(())),
            cancel_listeners: Arc::new(StdMutex::new(CancelListeners::default())),
        }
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

fn format_entry_line(entry: &BlackboardEntry) -> String {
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

        let core = if project_core && self.config.core_top_k > 0 {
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

        let working = if project_working && self.config.working_top_k > 0 {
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

        if core.is_empty() && working.is_empty() && archive.is_empty() && intents.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let mut blocks = vec!["[Shared Blackboard Projection]".to_owned()];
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

        let rendered = truncate_chars_safe(&blocks.join("\n\n"), self.config.max_projection_chars);
        model_ctx.messages.insert(0, ChatMessage::system(rendered));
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
}
