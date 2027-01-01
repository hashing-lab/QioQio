//! `RadixFrontierSinkHandle`: `FrontierSinkHandle` implementation for `M17` (`m17_radix_control`).
//!
//! Ingests `BridgeSinkRecord` batches (`M01` code/diff seeders, subagents, external sinks) into
//! `RadixSharedState`, persists `radix_state.json` + `radix_trace.jsonl`, and syncs high-signal
//! entries into `M16` via `AssetSyncProvider` (never promoting `Sensitivity::Secret`).

use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{AgentId, BlackboardStore, CoreResult};
use serde_json::{Value, json};

use crate::state_bridge::{
    AssetSyncProvider, BridgeAssetInput, BridgeSinkRecord, BridgeSinkReport, FrontierSinkHandle,
};

use super::observer::{parse_frontier_status, parse_reopen_trigger_value};
use super::state::{
    FrontierStatus, RadixSharedState, ReopenTrigger, normalize_vantage, surfaces_equivalent,
};
use super::trace::trace_event_from_state;

pub struct RadixFrontierSinkHandle {
    shared: Arc<RadixSharedState>,
    asset_sync: Option<Arc<dyn AssetSyncProvider>>,
}

impl RadixFrontierSinkHandle {
    pub fn new(
        shared: Arc<RadixSharedState>,
        asset_sync: Option<Arc<dyn AssetSyncProvider>>,
    ) -> Self {
        Self { shared, asset_sync }
    }
}

fn is_secret_marked(rec: &BridgeSinkRecord) -> bool {
    rec.dims.iter().any(|d| d.eq_ignore_ascii_case("secret"))
        || rec
            .meta
            .as_ref()
            .and_then(|m| m.get("sensitivity"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("secret"))
}

#[async_trait]
impl FrontierSinkHandle for RadixFrontierSinkHandle {
    async fn ingest_records(
        &self,
        _store: &dyn BlackboardStore,
        records: &[BridgeSinkRecord],
        default_dims: &[&str],
        evidence_event_id: Option<&str>,
        author: &AgentId,
    ) -> CoreResult<BridgeSinkReport> {
        let now_ms = self.shared.now_ms();
        let mut report = BridgeSinkReport::default();
        let mut trace_events = Vec::new();
        let mut asset_sync_items = Vec::new();

        self.shared.write_state(|state| {
            for rec in records {
                let uri = rec.uri.trim();
                if let Some(rt_val) = rec.reopen_trigger()
                    && let Some(trigger) = parse_reopen_trigger_value(rt_val)
                {
                    let target = (!uri.is_empty()).then_some(uri);
                    if matches!(
                        trigger,
                        ReopenTrigger::NewVantage { .. } | ReopenTrigger::EnvEpochBump { .. }
                    ) {
                        self.shared.reset_fact_recall_quota();
                    }
                    let reopened = state.apply_reopen_trigger(trigger.clone(), target, now_ms);
                    report.records_ingested += 1;
                    report.cells_updated += reopened;
                    trace_events.push(trace_event_from_state(
                        "reopen",
                        state,
                        rec.vantage().unwrap_or(""),
                        json!({
                            "trigger": trigger,
                            "target_surface": target,
                            "reopened_count": reopened,
                            "author": author.as_str(),
                        }),
                    ));
                    continue;
                }

                if uri.is_empty() {
                    continue;
                }

                let vantage = rec.vantage().map(normalize_vantage).unwrap_or_default();
                let priority = rec.priority().unwrap_or_else(|| {
                    if rec.trust.eq_ignore_ascii_case("confirmed") {
                        85
                    } else {
                        70
                    }
                });
                let condition = rec
                    .dims
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        default_dims
                            .first()
                            .copied()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("default");
                let status = parse_frontier_status(
                    rec.meta
                        .as_ref()
                        .and_then(|m| m.get("status"))
                        .and_then(Value::as_str),
                );

                let (created, updated) = state.upsert_frontier_entry_status(
                    uri, condition, &vantage, priority, status, now_ms,
                );
                if (created || updated)
                    && let Some(ev_id) = evidence_event_id
                {
                    let norm_surf = state.normalize_surface(uri);
                    if let Some(entry) = state.frontier.iter_mut().find(|e| {
                        surfaces_equivalent(&e.surface, &norm_surf)
                            && (e.vantage == vantage || vantage.is_empty() || e.vantage.is_empty())
                            && (!vantage.is_empty() || e.condition == condition)
                    }) && entry.last_evidence_ref.is_none()
                    {
                        entry.last_evidence_ref = Some(ev_id.to_owned());
                    }
                }

                report.records_ingested += 1;
                if created {
                    report.cells_created += 1;
                } else if updated {
                    report.cells_updated += 1;
                }

                if created || updated {
                    trace_events.push(trace_event_from_state(
                        "frontier_upsert",
                        state,
                        vantage.clone(),
                        json!({
                            "surface": uri,
                            "condition": condition,
                            "priority": priority,
                            "status": status,
                            "source": rec.source(),
                            "created": created,
                        }),
                    ));

                    let high_signal = priority >= 80
                        || rec.trust.eq_ignore_ascii_case("confirmed")
                        || rec.source() == Some("diff_hunk");
                    if high_signal && !is_secret_marked(rec) {
                        let asset_status = match status {
                            FrontierStatus::Explored => "verified",
                            FrontierStatus::Deferred => "deferred",
                            FrontierStatus::Blocked => "failed",
                            FrontierStatus::Unexplored | FrontierStatus::Reopened => "discovered",
                        };
                        let location = rec
                            .meta
                            .as_ref()
                            .and_then(|m| m.get("file"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        asset_sync_items.push(BridgeAssetInput {
                            title: uri.to_owned(),
                            kind: "surface".to_owned(),
                            status: asset_status.to_owned(),
                            vantage,
                            scope_dims: rec.dims.clone(),
                            summary: rec.source().map(|s| format!("source={s}; prio={priority}")),
                            location,
                            evidence_event_id: evidence_event_id.map(str::to_owned),
                            source_unit_id: None,
                        });
                    }
                }
            }
        });

        self.shared.persist();
        for ev in &trace_events {
            self.shared.emit_trace(ev);
        }

        if let Some(provider) = &self.asset_sync
            && !asset_sync_items.is_empty()
            && let Some(ctx) = self.shared.plugin_context()
        {
            match provider.sync_frontier_assets(&ctx, &asset_sync_items).await {
                Ok(sync_rep) => {
                    self.shared.emit_state_trace(
                        "asset_sync",
                        "",
                        json!({
                            "upserted": sync_rep.upserted_ids.len(),
                            "skipped": sync_rep.skipped,
                        }),
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "M16 asset sync from RadixFrontierSinkHandle failed");
                }
            }
        }

        Ok(report)
    }
}
