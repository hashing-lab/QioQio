//! Domain-agnostic `$QIOQIO_FRONTIER_SINK` JSONL sidecar ingestion, `frontier_upsert` tool,
//! and `state_bridge::FrontierSinkHandle` implementation for `M14`.
//!
//! Any subprocess, JIT pipeline (`jq`/`awk`/`python3 -c`), or internal indexer (`M01`) can
//! append schema-agnostic JSONL records to `$QIOQIO_FRONTIER_SINK`:
//! ```json
//! {"uri": "http://target/api/export", "dims": ["auth:unauth", "auth:role_a"], "trust": "confirmed", "meta": {"src": "probe"}}
//! ```
//! After each tool call completes, `M14` incrementally ingests newly appended bytes using a
//! per-path byte cursor, binds the tool call's `evidence_event_id`, caps ingestion at
//! [`MAX_SINK_RECORDS_PER_CALL`] (`500`), and silently skips malformed lines so tool execution
//! can never break.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state_bridge::{BridgeSinkRecord, BridgeSinkReport, FrontierSinkHandle};

use super::matrix::{
    DECOY_FLOOR, DEFAULT_PRIORITY, FrontierMatrix, FrontierTrust, INFERRED_PRIORITY,
};

pub const FRONTIER_SINK_ENV_VAR: &str = crate::state_bridge::consts::ENV_FRONTIER_SINK;
pub const MAX_SINK_RECORDS_PER_CALL: usize = 500;
pub const DEFAULT_SINK_DIMENSIONS: &[&str] = &["access", "input"];

fn default_sink_trust() -> FrontierTrust {
    FrontierTrust::Inferred
}

fn deserialize_dims<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        Some(OneOrMany::One(s)) => vec![s],
        Some(OneOrMany::Many(v)) => v,
        None => Vec::new(),
    })
}

/// Canonical JSONL record accepted by `$QIOQIO_FRONTIER_SINK`, `M01` indexers, and `frontier_upsert`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrontierSinkRecord {
    #[serde(alias = "surface", alias = "surface_key", alias = "target")]
    pub uri: String,
    #[serde(
        default,
        alias = "dimensions",
        alias = "dimension",
        deserialize_with = "deserialize_dims"
    )]
    pub dims: Vec<String>,
    #[serde(default = "default_sink_trust")]
    pub trust: FrontierTrust,
    #[serde(default)]
    pub priority: Option<f64>,
    #[serde(default)]
    pub meta: Option<Value>,
}

/// Summary returned by incremental sink ingestion or batch `frontier_upsert`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierSinkReport {
    pub lines_scanned: usize,
    pub records_ingested: usize,
    pub malformed_skipped: usize,
    pub truncated_over_cap: usize,
    pub cells_created: usize,
    pub cells_updated: usize,
}

fn default_priority_for_trust(trust: FrontierTrust) -> f64 {
    match trust {
        FrontierTrust::Confirmed => DEFAULT_PRIORITY,
        FrontierTrust::Inferred => INFERRED_PRIORITY,
        FrontierTrust::IsolatedNoise => DECOY_FLOOR,
    }
}

fn parse_bridge_trust(raw: &str) -> FrontierTrust {
    match raw.trim().to_ascii_lowercase().as_str() {
        "confirmed" | "high" | "verified" => FrontierTrust::Confirmed,
        "isolated_noise" | "decoy" | "low_confidence" | "noise" => FrontierTrust::IsolatedNoise,
        _ => FrontierTrust::Inferred,
    }
}

/// Shared ingestion core used by `$QIOQIO_FRONTIER_SINK`, `M01::seed_code_surfaces`, and `frontier_upsert`.
pub async fn ingest_frontier_records(
    store: &dyn BlackboardStore,
    records: &[FrontierSinkRecord],
    default_dims: &[&str],
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<FrontierSinkReport> {
    let fallback_dims: &[&str] = if default_dims.is_empty() {
        DEFAULT_SINK_DIMENSIONS
    } else {
        default_dims
    };
    let mut report = FrontierSinkReport::default();

    for rec in records {
        if report.records_ingested >= MAX_SINK_RECORDS_PER_CALL {
            report.truncated_over_cap += 1;
            continue;
        }
        let uri = rec.uri.trim();
        if uri.is_empty() {
            report.malformed_skipped += 1;
            continue;
        }
        let dims: Vec<String> = {
            let cleaned: Vec<String> = rec
                .dims
                .iter()
                .map(|d| d.trim())
                .filter(|d| !d.is_empty())
                .map(str::to_owned)
                .collect();
            if cleaned.is_empty() {
                fallback_dims.iter().map(|&d| d.to_owned()).collect()
            } else {
                cleaned
            }
        };
        let prio = rec
            .priority
            .filter(|p| p.is_finite() && *p > 0.0)
            .map(|p| p.clamp(DECOY_FLOOR, 2.0))
            .unwrap_or_else(|| default_priority_for_trust(rec.trust));
        for dim in &dims {
            let (_, created) = FrontierMatrix::upsert_cell_with_trust(
                store,
                uri,
                dim,
                prio,
                rec.trust,
                evidence_event_id,
                rec.meta.clone(),
                author,
            )
            .await?;
            if created {
                report.cells_created += 1;
            } else {
                report.cells_updated += 1;
            }
        }
        report.records_ingested += 1;
    }

    Ok(report)
}

/// Incrementally reads newly appended JSONL lines from `sink_path` starting at the tracked byte
/// cursor, capping ingestion at [`MAX_SINK_RECORDS_PER_CALL`] and skipping malformed lines safely.
pub async fn ingest_frontier_sink_delta(
    store: &dyn BlackboardStore,
    sink_path: &Path,
    cursors: &StdMutex<HashMap<PathBuf, u64>>,
    default_dims: &[&str],
    evidence_event_id: Option<&str>,
    author: &AgentId,
) -> CoreResult<FrontierSinkReport> {
    let Ok(meta) = std::fs::metadata(sink_path) else {
        return Ok(FrontierSinkReport::default());
    };
    let file_len = meta.len();
    let start_offset = {
        let g = cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = g.get(sink_path).copied().unwrap_or(0);
        if file_len < prev { 0 } else { prev }
    };
    if file_len <= start_offset {
        return Ok(FrontierSinkReport::default());
    }

    let mut file = match std::fs::File::open(sink_path) {
        Ok(f) => f,
        Err(_) => return Ok(FrontierSinkReport::default()),
    };
    if file.seek(SeekFrom::Start(start_offset)).is_err() {
        return Ok(FrontierSinkReport::default());
    }
    const MAX_DELTA_READ_BYTES: u64 = 4 * 1024 * 1024;
    let mut raw_buf = Vec::new();
    let _ = file.take(MAX_DELTA_READ_BYTES).read_to_end(&mut raw_buf);
    {
        let mut g = cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.insert(sink_path.to_path_buf(), file_len);
    }

    let text = String::from_utf8_lossy(&raw_buf);
    let mut parsed = Vec::new();
    let mut lines_scanned = 0usize;
    let mut malformed_skipped = 0usize;
    let mut truncated_over_cap = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        lines_scanned += 1;
        match serde_json::from_str::<FrontierSinkRecord>(line) {
            Ok(rec) if !rec.uri.trim().is_empty() => {
                if parsed.len() < MAX_SINK_RECORDS_PER_CALL {
                    parsed.push(rec);
                } else {
                    truncated_over_cap += 1;
                }
            }
            _ => {
                malformed_skipped += 1;
            }
        }
    }

    let mut report =
        ingest_frontier_records(store, &parsed, default_dims, evidence_event_id, author).await?;
    report.lines_scanned = lines_scanned;
    report.malformed_skipped += malformed_skipped;
    report.truncated_over_cap += truncated_over_cap;
    Ok(report)
}

/// Parses `frontier_upsert` tool arguments into one or more [`FrontierSinkRecord`] entries.
pub(crate) fn parse_frontier_upsert_args(args: &Value) -> CoreResult<Vec<FrontierSinkRecord>> {
    if let Some(raw_records) = args.get("records") {
        let parsed_val: Value = match raw_records {
            Value::String(s) => serde_json::from_str(s.trim()).map_err(|e| {
                CoreError::tool(
                    "frontier_upsert",
                    format!("invalid JSON string in 'records': {e}"),
                )
            })?,
            other => other.clone(),
        };
        let items: Vec<Value> = match parsed_val {
            Value::Array(arr) => arr,
            Value::Object(_) => vec![parsed_val],
            _ => {
                return Err(CoreError::tool(
                    "frontier_upsert",
                    "'records' must be a JSON array (or JSON-encoded array string) of objects",
                ));
            }
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let rec: FrontierSinkRecord = serde_json::from_value(item).map_err(|e| {
                CoreError::tool("frontier_upsert", format!("invalid record in 'records': {e}"))
            })?;
            out.push(rec);
        }
        if out.is_empty() {
            return Err(CoreError::tool(
                "frontier_upsert",
                "'records' array must not be empty",
            ));
        }
        return Ok(out);
    }
    let rec: FrontierSinkRecord = serde_json::from_value(args.clone()).map_err(|e| {
        CoreError::tool(
            "frontier_upsert",
            format!("expected 'uri' (or 'records' array): {e}"),
        )
    })?;
    Ok(vec![rec])
}

/// Zero-size bridge handle injected into `M01` exclusively when `M14` is mounted.
#[derive(Clone, Copy, Debug, Default)]
pub struct M14FrontierSinkHandle;

#[async_trait]
impl FrontierSinkHandle for M14FrontierSinkHandle {
    async fn ingest_records(
        &self,
        store: &dyn BlackboardStore,
        records: &[BridgeSinkRecord],
        default_dims: &[&str],
        evidence_event_id: Option<&str>,
        author: &AgentId,
    ) -> CoreResult<BridgeSinkReport> {
        let converted: Vec<FrontierSinkRecord> = records
            .iter()
            .map(|r| FrontierSinkRecord {
                uri: r.uri.clone(),
                dims: r.dims.clone(),
                trust: parse_bridge_trust(&r.trust),
                priority: None,
                meta: r.meta.clone(),
            })
            .collect();
        let report = ingest_frontier_records(
            store,
            &converted,
            default_dims,
            evidence_event_id,
            author,
        )
        .await?;
        Ok(BridgeSinkReport {
            records_ingested: report.records_ingested,
            cells_created: report.cells_created,
            cells_updated: report.cells_updated,
        })
    }
}

/// Atomic structured tool exposed by `M14` for registering frontier surface nodes.
pub struct FrontierUpsertTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for FrontierUpsertTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert(
            "uri".to_owned(),
            json!({
                "type": "string",
                "description": "Domain-agnostic surface URI or identifier (e.g. 'GET /api/export', 'Vault.sol::withdraw', 'tcp://172.18.0.2:8080')"
            }),
        );
        params.insert(
            "dims".to_owned(),
            json!({
                "type": "array",
                "items": { "type": "string" },
                "description": "Optional orthogonal test/audit dimensions (defaults to ['access', 'input'])"
            }),
        );
        params.insert(
            "trust".to_owned(),
            json!({
                "type": "string",
                "enum": ["confirmed", "inferred", "isolated_noise"],
                "description": "Confidence level (default: 'inferred'; only 'confirmed' blocks M07 stop gate)"
            }),
        );
        params.insert(
            "meta".to_owned(),
            json!({
                "type": "object",
                "description": "Optional structured metadata attached to the frontier cell"
            }),
        );
        params.insert(
            "records".to_owned(),
            json!({
                "type": "array",
                "items": { "type": "object" },
                "description": "Optional batch array of {uri, dims?, trust?, meta?} records"
            }),
        );
        ToolSpec::new(
            "frontier_upsert",
            "Register one or more domain-agnostic surfaces into M14 FrontierMatrix with explicit trust ('confirmed' | 'inferred' | 'isolated_noise').",
            params,
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let records = parse_frontier_upsert_args(&args)?;
        let report = ingest_frontier_records(
            self.store.as_ref(),
            &records,
            DEFAULT_SINK_DIMENSIONS,
            None,
            &ctx.agent_id,
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?))
    }
}
