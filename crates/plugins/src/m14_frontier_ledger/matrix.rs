//! Zero free-text 2-D orthogonal coverage matrix (`FrontierMatrix`) for `M14`.
//!
//! Guarantees:
//! - Strictly structured cell state (`(surface_key, dimension)`) with zero free-text notes.
//! - Confidence gating: only `Confirmed` cells block `M07` stop gates; `Inferred` and
//!   `IsolatedNoise` (`0.05` floor) never deadlock termination.
//! - Fine-grained `ScopedTried` + `0.25^zero_gain_streak` backoff (floor `0.005`) + exact
//!   duplicate-scope rejection.
//! - False-negative guardrail: refuses `HardClosed` when `evidence_event_id` reflects only a
//!   bounded subset miss OR a shallow gateway/syntax/format error (e.g. `400/422`, CLI usage).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, EventLog, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::ledger::slugify;
use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::carrier::{
    ArtifactAliasIndex, is_relative_service_route, normalize_local_carrier_path,
    resolve_carrier_root_with_mode, strip_local_locator_scheme,
};
use super::coalesce::{ShortToken, deserialize_short_token_set, split_carrier_and_sub_anchor};
use super::dimensions::{
    AnalysisAspect, SurfaceCanonicalizationMode, WaitCondition, bump_ledger_version,
    canonicalize_surface_key_with_mode, current_ledger_version, extract_target_host,
    load_surface_canonicalization_mode, select_host_fair_top_k,
};
use super::governance::{
    PrefixDampingRecord, load_active_assets, load_prefix_damping_map,
};
use super::ledger::load_active_evidence;
pub use super::policy::{derive_path_prefix, is_shallow_syntax_or_gateway_error};
use super::policy::{
    ClosureOrigin, ClosureProofKind, FrontierScoringContext, FrontierWavePhase, PriorityBoostLease,
    PriorityBreakdown, PriorityTier, ProbeDisposition, QUEUE_SNAPSHOT_KEY, QueuePrioritySnapshot,
    ScopeDescriptor, ScopeDuplicateCheck, TriedScopeRecord, check_duplicate_scope,
    compute_effective_priority, compute_priority_breakdown_with_context, default_expandable_true,
    fnv1a_64, is_bounded_subset_scope, is_expandable_scoped_cell, is_transport_failure_event,
    rank_frontier_queue_with_context,
};
use super::scheduler::{
    boost_upstream_privilege_cells_for_waiter, claim_cells, pop_fair_wave_batch,
};

pub const FRONTIER_CELL_PREFIX: &str = "frontier/cell/";
pub const SEALED_DELIVERABLE_META_KEY: &str = "sealed_deliverable";
pub const HANDOFF_META_KEY: &str = "handoff";

const MAX_HANDOFF_ITEMS: usize = 4;
const MAX_HANDOFF_ITEM_CHARS: usize = 160;

/// Lenient serde deserializer accepting either a JSON array of strings, a single scalar string,
/// or `null` (defaulting to empty `Vec`). Prevents a single scalar-vs-array typo in model JSON
/// from silently dropping an entire slice or curation directive.
pub fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![trimmed.to_owned()])
            }
        }
        Value::Array(items) => Ok(items
            .into_iter()
            .filter_map(|item| match item {
                Value::String(s) => {
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect()),
        Value::Number(n) => Ok(vec![n.to_string()]),
        _ => Ok(Vec::new()),
    }
}

/// Lenient serde deserializer for `Option<String>` accepting a string, an array of strings (joined
/// with `"; "`), or `null`.
pub fn deserialize_opt_string_or_first<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items
                .into_iter()
                .filter_map(|item| match item {
                    Value::String(s) => {
                        let t = s.trim();
                        (!t.is_empty()).then(|| t.to_owned())
                    }
                    _ => None,
                })
                .collect();
            Ok((!parts.is_empty()).then(|| parts.join("; ")))
        }
        Value::Number(n) => Ok(Some(n.to_string())),
        _ => Ok(None),
    }
}

/// Lenient serde deserializer for `Option<SliceHandoff>` so malformed optional handoff payloads
/// degrade cleanly (converting a plain string to `hypothesis` or degrading invalid types to
/// `None`) instead of dropping the enclosing slice or curation item.
pub fn deserialize_lenient_handoff<'de, D>(
    deserializer: D,
) -> Result<Option<SliceHandoff>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| SliceHandoff {
                hypothesis: Some(trimmed.to_owned()),
                ..SliceHandoff::default()
            }))
        }
        Value::Object(_) => Ok(serde_json::from_value::<SliceHandoff>(val).ok()),
        _ => Ok(None),
    }
}

/// Domain-agnostic pre-flight guidance attached by the Synthesizer to a frontier slice so the next
/// cold worker reuses established handles/artifacts, executes an explicit positive experiment
/// contract (`hypothesis`), and skips already-excluded pitfalls with zero extra planning round-trips.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceHandoff {
    #[serde(
        default,
        alias = "reuse",
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub reuse_handles: Vec<String>,
    #[serde(
        default,
        alias = "start",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_first"
    )]
    pub starting_artifact: Option<String>,
    /// Positive experiment contract for the cold worker to test first (untruncated).
    #[serde(
        default,
        alias = "required_scope",
        alias = "experiment",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_first"
    )]
    pub hypothesis: Option<String>,
    #[serde(
        default,
        alias = "avoid",
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub avoid_pitfalls: Vec<String>,
}

impl SliceHandoff {
    fn clip_field(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let compact = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = compact.chars();
        let head: String = chars.by_ref().take(MAX_HANDOFF_ITEM_CHARS).collect();
        if chars.next().is_some() {
            Some(format!("{head}..."))
        } else {
            Some(head)
        }
    }

    fn normalize_untruncated(raw: &str) -> Option<String> {
        let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        (!compact.is_empty()).then_some(compact)
    }

    pub fn sanitized(&self) -> Self {
        let mut reuse_handles = Vec::new();
        for item in &self.reuse_handles {
            if reuse_handles.len() >= MAX_HANDOFF_ITEMS {
                break;
            }
            if let Some(clean) = Self::clip_field(item)
                && !reuse_handles.iter().any(|existing| existing == &clean)
            {
                reuse_handles.push(clean);
            }
        }
        let starting_artifact = self
            .starting_artifact
            .as_deref()
            .and_then(Self::clip_field);
        let hypothesis = self
            .hypothesis
            .as_deref()
            .and_then(Self::normalize_untruncated);
        let mut avoid_pitfalls = Vec::new();
        for item in &self.avoid_pitfalls {
            if avoid_pitfalls.len() >= MAX_HANDOFF_ITEMS {
                break;
            }
            if let Some(clean) = Self::normalize_untruncated(item)
                && !avoid_pitfalls.iter().any(|existing| existing == &clean)
            {
                avoid_pitfalls.push(clean);
            }
        }
        Self {
            reuse_handles,
            starting_artifact,
            hypothesis,
            avoid_pitfalls,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.reuse_handles.is_empty()
            && self
                .starting_artifact
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self
                .hypothesis
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self.avoid_pitfalls.is_empty()
    }
}
pub const DEFAULT_PRIORITY: f64 = 1.0;
pub const INFERRED_PRIORITY: f64 = 0.70;
pub const DECOY_FLOOR: f64 = 0.05;
pub const DEFAULT_CIRCUIT_BREAKER_STRIKES: u32 = 3;
pub const DEFAULT_MAX_ENV_ERROR_RETRIES: u32 = 3;

/// Domain-agnostic confidence level for a `FrontierMatrix` cell.
/// Deserializes leniently so model-emitted variants (e.g. `"likely"`, `"medium"`) map to
/// `Inferred` instead of aborting structured payload parsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierTrust {
    #[default]
    Confirmed,
    Inferred,
    IsolatedNoise,
}

impl FrontierTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Inferred => "inferred",
            Self::IsolatedNoise => "isolated_noise",
        }
    }
}

impl<'de> Deserialize<'de> for FrontierTrust {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "confirmed" | "high" | "verified" | "certain" | "active" => Self::Confirmed,
            "isolated_noise" | "decoy" | "low_confidence" | "low" | "noise" => Self::IsolatedNoise,
            _ => Self::Inferred,
        })
    }
}

fn default_frontier_trust() -> FrontierTrust {
    FrontierTrust::Confirmed
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FrontierCellState {
    Uncovered,
    InProgress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_by: Option<String>,
        claimed_at: DateTime<Utc>,
    },
    Verified {
        evidence_event_id: String,
    },
    HardClosed {
        evidence_event_id: String,
    },
    ScopedTried {
        #[serde(default)]
        scopes: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tried_scopes: Vec<TriedScopeRecord>,
        #[serde(default = "default_expandable_true")]
        expandable: bool,
        attempts: u32,
        last_event_id: String,
    },
    EnvError {
        retries: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_event_id: Option<String>,
    },
    ReopenCandidate {
        reason: String,
        #[serde(default)]
        prior_scopes: BTreeSet<String>,
    },
}

impl FrontierCellState {
    pub fn is_dispatchable(&self) -> bool {
        match self {
            Self::Uncovered | Self::ReopenCandidate { .. } => true,
            Self::EnvError { retries, .. } => *retries < DEFAULT_MAX_ENV_ERROR_RETRIES,
            _ => false,
        }
    }

    pub fn is_env_error_exhausted(&self) -> bool {
        matches!(
            self,
            Self::EnvError { retries, .. } if *retries >= DEFAULT_MAX_ENV_ERROR_RETRIES
        )
    }

    pub fn is_covered(&self) -> bool {
        matches!(
            self,
            Self::Verified { .. } | Self::HardClosed { .. } | Self::ScopedTried { .. }
        )
    }
}

/// Strictly structured, zero-free-text frontier cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierCell {
    pub cell_key: String,
    pub surface_key: String,
    pub dimension: String,
    pub path_prefix: String,
    pub state: FrontierCellState,
    pub base_priority: f64,
    #[serde(default)]
    pub is_decoy_candidate: bool,
    #[serde(default = "default_frontier_trust")]
    pub trust: FrontierTrust,
    #[serde(default)]
    pub consecutive_scoped_strikes: u32,
    #[serde(default)]
    pub zero_gain_streak: u32,
    #[serde(default)]
    pub circuit_broken: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_break_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fact_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tried_scopes: Vec<TriedScopeRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_dimension: Option<AnalysisAspect>,
    #[serde(
        default,
        alias = "sub_tags",
        deserialize_with = "deserialize_short_token_set",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub intent_tags: BTreeSet<ShortToken>,
    #[serde(
        default,
        deserialize_with = "deserialize_short_token_set",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub sub_anchors: BTreeSet<ShortToken>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub linked_evidence_ids: BTreeSet<String>,
    #[serde(default)]
    pub wait_condition: WaitCondition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_tier: Option<PriorityTier>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_boosts: Vec<PriorityBoostLease>,
    #[serde(default)]
    pub created_at_version: u64,
    #[serde(default)]
    pub reopened_at_version: u64,
    #[serde(default)]
    pub reopen_count: u8,
    #[serde(default)]
    pub closure_proof: ClosureProofKind,
    #[serde(default)]
    pub closure_origin: ClosureOrigin,
    #[serde(default)]
    pub closed_at_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_priority_breakdown: Option<PriorityBreakdown>,
    #[serde(default)]
    pub ledger_version: u64,
    pub updated_at: DateTime<Utc>,
}

impl FrontierCell {
    pub fn is_sealed_deliverable(&self) -> bool {
        self.meta
            .as_ref()
            .and_then(|v| v.get(SEALED_DELIVERABLE_META_KEY))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn set_sealed_deliverable(&mut self, sealed: bool) {
        let obj = self
            .meta
            .get_or_insert_with(|| serde_json::json!({}))
            .as_object_mut();
        if let Some(map) = obj {
            map.insert(
                SEALED_DELIVERABLE_META_KEY.to_owned(),
                Value::Bool(sealed),
            );
        }
    }

    pub fn handoff(&self) -> Option<SliceHandoff> {
        self.meta
            .as_ref()
            .and_then(|v| v.get(HANDOFF_META_KEY))
            .and_then(|v| serde_json::from_value::<SliceHandoff>(v.clone()).ok())
            .map(|h| h.sanitized())
            .filter(|h| !h.is_empty())
    }

    pub fn set_handoff(&mut self, handoff: &SliceHandoff) {
        let clean = handoff.sanitized();
        if clean.is_empty() {
            return;
        }
        if let Ok(val) = serde_json::to_value(&clean)
            && let Some(map) = self
                .meta
                .get_or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
        {
            map.insert(HANDOFF_META_KEY.to_owned(), val);
        }
    }

    pub fn origin_consultant(&self) -> Option<super::council_scoring::ConsultantOrigin> {
        self.meta
            .as_ref()
            .and_then(|v| v.get(super::council_scoring::ORIGIN_CONSULTANT_META_KEY))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn set_origin_consultant(&mut self, origin: &super::council_scoring::ConsultantOrigin) {
        if let Ok(val) = serde_json::to_value(origin)
            && let Some(map) = self
                .meta
                .get_or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
        {
            map.insert(
                super::council_scoring::ORIGIN_CONSULTANT_META_KEY.to_owned(),
                val,
            );
        }
    }

    pub fn effective_trust(&self) -> FrontierTrust {
        if self.is_decoy_candidate || self.trust == FrontierTrust::IsolatedNoise {
            FrontierTrust::IsolatedNoise
        } else {
            self.trust
        }
    }

    pub fn effective_priority(&self, prefix_map: &BTreeMap<String, PrefixDampingRecord>) -> f64 {
        compute_effective_priority(self, prefix_map)
    }

    pub fn is_expandable_scoped(&self) -> bool {
        is_expandable_scoped_cell(self)
    }

    pub fn check_scope_duplicate(&self, scope_key: &str) -> ScopeDuplicateCheck {
        check_duplicate_scope(self, scope_key)
    }

    pub fn is_high_priority_remaining(&self) -> bool {
        if self.effective_trust() != FrontierTrust::Confirmed
            || self.circuit_broken
            || self.wait_condition.is_waiting()
            || self.priority_tier == Some(PriorityTier::Deferred)
            || self.base_priority <= DECOY_FLOOR
        {
            return false;
        }
        match self.state {
            FrontierCellState::Uncovered
            | FrontierCellState::InProgress { .. }
            | FrontierCellState::ReopenCandidate { .. } => true,
            FrontierCellState::EnvError { retries, .. } => retries < DEFAULT_MAX_ENV_ERROR_RETRIES,
            FrontierCellState::Verified { .. }
            | FrontierCellState::HardClosed { .. }
            | FrontierCellState::ScopedTried { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierSummary {
    pub total: usize,
    pub covered: usize,
    pub verified: usize,
    pub hard_closed: usize,
    pub scoped_tried: usize,
    pub uncovered: usize,
    pub in_progress: usize,
    pub reopen_candidates: usize,
    pub env_error: usize,
    #[serde(default)]
    pub env_error_exhausted: usize,
    pub circuit_broken: usize,
    pub decoy_candidates: usize,
    pub high_priority_remaining: usize,
    #[serde(default)]
    pub confirmed_uncovered: usize,
    #[serde(default)]
    pub expandable_scoped_tried: usize,
    #[serde(default)]
    pub waiting_prerequisite: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierUpdateKind {
    Verified,
    HardClosed,
    ScopedTried,
    EnvError,
}

impl FrontierUpdateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::HardClosed => "hard_closed",
            Self::ScopedTried => "scoped_tried",
            Self::EnvError => "env_error",
        }
    }
}

/// Strictly structured verdict update — zero free-text notes or next-step directives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierCellUpdate {
    pub surface_key: String,
    pub dimension: String,
    pub outcome: FrontierUpdateKind,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_descriptor: Option<ScopeDescriptor>,
    #[serde(default)]
    pub disposition: ProbeDisposition,
    pub evidence_event_id: String,
    #[serde(default)]
    pub linked_new_facts: Vec<String>,
    #[serde(default)]
    pub differential_signal: bool,
    #[serde(default)]
    pub discovered_new_surfaces: bool,
    #[serde(default)]
    pub expandable: Option<bool>,
    #[serde(default)]
    pub closure_proof: ClosureProofKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untested_gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation: Option<String>,
    pub author: AgentId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierUpdateResult {
    pub cell: FrontierCell,
    pub rejected_circuit_broken: bool,
    #[serde(default)]
    pub rejected_duplicate_scope: bool,
    #[serde(default)]
    pub rejected_shallow_hard_close: bool,
    #[serde(default)]
    pub rejected_unproven_hard_close: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_scope_advisory: Option<String>,
    pub downgraded_to_env_error: bool,
    pub tripped_circuit_breaker: bool,
}

pub fn frontier_cell_key(surface_key: &str, dimension: &str) -> String {
    frontier_cell_key_with_mode(
        surface_key,
        dimension,
        SurfaceCanonicalizationMode::EndpointStructural,
    )
}

pub fn frontier_cell_key_with_mode(
    surface_key: &str,
    dimension: &str,
    mode: SurfaceCanonicalizationMode,
) -> String {
    let norm_surface = canonicalize_surface_key_with_mode(surface_key, mode);
    let norm_dim = dimension.trim();
    let hash = fnv1a_hex(format!("{norm_surface}\0{norm_dim}").as_bytes());
    format!(
        "{FRONTIER_CELL_PREFIX}{}-{}-{}",
        slugify(&norm_surface),
        slugify(norm_dim),
        &hash[..10]
    )
}

pub struct FrontierMatrix;

impl FrontierMatrix {
    pub async fn load_all(store: &dyn BlackboardStore) -> CoreResult<Vec<FrontierCell>> {
        let entries = store
            .list(BlackboardQuery {
                layer: None,
                kind: None,
                prefix: Some(FRONTIER_CELL_PREFIX.to_owned()),
                top_k: LEDGER_QUERY_TOP_K,
            })
            .await?;
        let mut cells = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Ok(cell) = serde_json::from_value::<FrontierCell>(entry.value) {
                cells.push(cell);
            }
        }
        Ok(cells)
    }

    pub async fn get_cell(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
    ) -> CoreResult<Option<FrontierCell>> {
        let mode = load_surface_canonicalization_mode(store).await;
        let key = frontier_cell_key_with_mode(surface_key, dimension, mode);
        if let Some(entry) = store.read(&key).await? {
            return Ok(Some(serde_json::from_value::<FrontierCell>(entry.value)?));
        }
        let (canon_dim, _) = AnalysisAspect::from_raw(dimension);
        if !dimension.trim().eq_ignore_ascii_case(canon_dim.as_str()) {
            let canon_key = frontier_cell_key_with_mode(surface_key, canon_dim.as_str(), mode);
            if let Some(entry) = store.read(&canon_key).await? {
                return Ok(Some(serde_json::from_value::<FrontierCell>(entry.value)?));
            }
        }
        let (carrier, sub_anchor) = split_carrier_and_sub_anchor(surface_key);
        if sub_anchor.is_some() {
            for dim_candidate in [dimension, canon_dim.as_str()] {
                let carrier_key = frontier_cell_key_with_mode(&carrier, dim_candidate, mode);
                if let Some(entry) = store.read(&carrier_key).await? {
                    return Ok(Some(serde_json::from_value::<FrontierCell>(entry.value)?));
                }
            }
        }
        // Fallback: resolve local scheme/path/artifact aliases onto the canonical carrier root.
        if extract_target_host(&carrier).is_none() && !is_relative_service_route(&carrier) {
            let aliases = ArtifactAliasIndex::load(store).await?;
            let root = resolve_carrier_root_with_mode(surface_key, &aliases, mode);
            if !root.canonical_surface.is_empty() && root.canonical_surface != surface_key {
                for dim_candidate in [dimension, canon_dim.as_str()] {
                    let alias_key =
                        frontier_cell_key_with_mode(&root.canonical_surface, dim_candidate, mode);
                    if let Some(entry) = store.read(&alias_key).await? {
                        return Ok(Some(serde_json::from_value::<FrontierCell>(entry.value)?));
                    }
                }
            }
        }
        Ok(None)
    }

    pub async fn check_scope_duplicate(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        scope_key: &str,
    ) -> CoreResult<ScopeDuplicateCheck> {
        let Some(cell) = Self::get_cell(store, surface_key, dimension).await? else {
            return Ok(ScopeDuplicateCheck::fresh());
        };
        Ok(check_duplicate_scope(&cell, scope_key))
    }

    pub(super) async fn write_cell(
        store: &dyn BlackboardStore,
        cell: &FrontierCell,
        author: &AgentId,
    ) -> CoreResult<()> {
        let entry = BlackboardEntry::new(
            cell.cell_key.clone(),
            BlackboardLayer::Working,
            BlackboardEntryKind::Hint,
            serde_json::to_value(cell)?,
            author.clone(),
        );
        store.write(entry).await?;
        Ok(())
    }

    pub async fn upsert_cell(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        base_priority: f64,
        is_decoy_candidate: bool,
        author: &AgentId,
    ) -> CoreResult<(FrontierCell, bool)> {
        let trust = if is_decoy_candidate {
            FrontierTrust::IsolatedNoise
        } else {
            FrontierTrust::Confirmed
        };
        Self::upsert_cell_with_trust(
            store,
            surface_key,
            dimension,
            base_priority,
            trust,
            None,
            None,
            author,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_cell_with_trust(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        base_priority: f64,
        trust: FrontierTrust,
        evidence_event_id: Option<&str>,
        meta: Option<Value>,
        author: &AgentId,
    ) -> CoreResult<(FrontierCell, bool)> {
        Self::upsert_cell_with_tier(
            store,
            surface_key,
            dimension,
            base_priority,
            None,
            trust,
            evidence_event_id,
            meta,
            author,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_cell_with_tier(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimension: &str,
        base_priority: f64,
        priority_tier: Option<PriorityTier>,
        trust: FrontierTrust,
        evidence_event_id: Option<&str>,
        meta: Option<Value>,
        author: &AgentId,
    ) -> CoreResult<(FrontierCell, bool)> {
        let mode = load_surface_canonicalization_mode(store).await;
        let mut canonical = canonicalize_surface_key_with_mode(surface_key, mode);
        let (local_body, had_local_scheme) = strip_local_locator_scheme(&canonical);
        if had_local_scheme {
            let norm = normalize_local_carrier_path(local_body);
            if !norm.is_empty() {
                canonical = norm;
            }
        } else if extract_target_host(&canonical).is_none()
            && !is_relative_service_route(&canonical)
            && !canonical.contains("::")
            && !canonical.chars().any(char::is_whitespace)
        {
            let norm = normalize_local_carrier_path(&canonical);
            if !norm.is_empty() {
                canonical = norm;
            }
        }
        let surface_key = canonical.as_str();
        let dimension = dimension.trim();
        if surface_key.is_empty() || dimension.is_empty() {
            return Err(CoreError::Blackboard(
                "frontier surface_key and dimension must not be empty".to_owned(),
            ));
        }

        let (canon_dim, intent_tag) = AnalysisAspect::from_raw(dimension);
        let is_decoy_candidate = trust == FrontierTrust::IsolatedNoise;
        let cell_key = frontier_cell_key_with_mode(surface_key, dimension, mode);
        let raw_base = priority_tier
            .map(PriorityTier::base_score)
            .unwrap_or(base_priority);
        let effective_base = match trust {
            FrontierTrust::IsolatedNoise => raw_base.min(DECOY_FLOOR),
            FrontierTrust::Inferred => raw_base.clamp(0.05, INFERRED_PRIORITY),
            FrontierTrust::Confirmed => raw_base.clamp(0.05, 1.40),
        };
        let trust_rank = |t: FrontierTrust| -> u8 {
            match t {
                FrontierTrust::IsolatedNoise => 0,
                FrontierTrust::Inferred => 1,
                FrontierTrust::Confirmed => 2,
            }
        };

        let exact_existing = store
            .read(&cell_key)
            .await?
            .and_then(|e| serde_json::from_value::<FrontierCell>(e.value).ok());
        if let Some(mut existing) = exact_existing {
            let mut changed = false;
            if trust_rank(trust) > trust_rank(existing.effective_trust()) {
                existing.trust = trust;
                existing.is_decoy_candidate = is_decoy_candidate;
                if existing.priority_tier.is_none() {
                    existing.base_priority = effective_base;
                }
                changed = true;
            }
            // Do NOT unconditionally max-ratchet `base_priority` on passive re-upsert.
            // Only apply an explicit `priority_tier` when the cell is not already explicitly `Deferred`.
            if let Some(new_tier) = priority_tier
                && existing.priority_tier != Some(PriorityTier::Deferred)
            {
                let should_update_tier = match existing.priority_tier {
                    None => true,
                    Some(old_tier) => new_tier > old_tier,
                };
                if should_update_tier {
                    existing.priority_tier = Some(new_tier);
                    existing.base_priority = match existing.effective_trust() {
                        FrontierTrust::IsolatedNoise => new_tier.base_score().min(DECOY_FLOOR),
                        FrontierTrust::Inferred => {
                            new_tier.base_score().clamp(0.05, INFERRED_PRIORITY)
                        }
                        FrontierTrust::Confirmed => new_tier.base_score().clamp(0.05, 1.40),
                    };
                    changed = true;
                }
            }
            if existing.evidence_event_id.is_none()
                && let Some(ev) = evidence_event_id.filter(|s| !s.trim().is_empty())
            {
                existing.evidence_event_id = Some(ev.trim().to_owned());
                changed = true;
            }
            if existing.canonical_dimension.is_none() {
                existing.canonical_dimension = Some(canon_dim);
                changed = true;
            }
            if let Some(tag) = intent_tag
                && existing.intent_tags.insert(tag)
            {
                changed = true;
            }
            if let Some(incoming_meta) = meta {
                if existing.meta.is_none() {
                    existing.meta = Some(incoming_meta);
                    changed = true;
                } else if let (Some(Value::Object(dst)), Value::Object(src)) =
                    (existing.meta.as_mut(), incoming_meta)
                {
                    let can_update_mutable = !matches!(
                        existing.state,
                        FrontierCellState::Verified { .. } | FrontierCellState::HardClosed { .. }
                    );
                    for (k, v) in src {
                        let is_updatable_key = k == HANDOFF_META_KEY
                            || k == super::council_scoring::ORIGIN_CONSULTANT_META_KEY;
                        if is_updatable_key && can_update_mutable {
                            if dst.get(&k) != Some(&v) {
                                dst.insert(k, v);
                                changed = true;
                            }
                        } else if !dst.contains_key(&k) {
                            dst.insert(k, v);
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                existing.ledger_version = bump_ledger_version(store, author).await?;
                existing.updated_at = Utc::now();
                Self::write_cell(store, &existing, author).await?;
            }
            return Ok((existing, false));
        }

        let mut intent_tags = BTreeSet::new();
        if let Some(tag) = intent_tag {
            intent_tags.insert(tag);
        }
        let ver = bump_ledger_version(store, author).await?;
        let cell = FrontierCell {
            cell_key,
            surface_key: surface_key.to_owned(),
            dimension: dimension.to_owned(),
            path_prefix: derive_path_prefix(surface_key),
            state: FrontierCellState::Uncovered,
            base_priority: effective_base,
            is_decoy_candidate,
            trust,
            consecutive_scoped_strikes: 0,
            zero_gain_streak: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            last_fact_version: None,
            evidence_event_id: evidence_event_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            meta,
            tried_scopes: Vec::new(),
            reopen_reason: None,
            canonical_dimension: Some(canon_dim),
            intent_tags,
            sub_anchors: BTreeSet::new(),
            linked_evidence_ids: BTreeSet::new(),
            wait_condition: WaitCondition::None,
            priority_tier,
            active_boosts: Vec::new(),
            created_at_version: ver,
            reopened_at_version: 0,
            reopen_count: 0,
            closure_proof: ClosureProofKind::BoundedSample,
            closure_origin: ClosureOrigin::Worker,
            closed_at_version: 0,
            last_priority_breakdown: None,
            ledger_version: ver,
            updated_at: Utc::now(),
        };
        Self::write_cell(store, &cell, author).await?;
        Ok((cell, true))
    }

    pub async fn register_surface(
        store: &dyn BlackboardStore,
        surface_key: &str,
        dimensions: &[&str],
        base_priority: f64,
        is_decoy_candidate: bool,
        author: &AgentId,
    ) -> CoreResult<Vec<FrontierCell>> {
        let mut out = Vec::with_capacity(dimensions.len());
        for dim in dimensions {
            let (cell, _) = Self::upsert_cell(
                store,
                surface_key,
                dim,
                base_priority,
                is_decoy_candidate,
                author,
            )
            .await?;
            out.push(cell);
        }
        Ok(out)
    }

    pub async fn record_cell_result(
        store: &dyn BlackboardStore,
        event_log: Option<&dyn EventLog>,
        update: FrontierCellUpdate,
        max_strikes: u32,
    ) -> CoreResult<FrontierUpdateResult> {
        Self::record_cell_result_with_guard(store, event_log, update, max_strikes, false).await
    }

    /// Records a probe outcome on a frontier cell, optionally enforcing the domain-agnostic
    /// anti-false-disproof discipline (fail-closed `HardClosed` proof requirement and first-attempt
    /// `expandable: false` protection).
    pub async fn record_cell_result_with_guard(
        store: &dyn BlackboardStore,
        event_log: Option<&dyn EventLog>,
        update: FrontierCellUpdate,
        max_strikes: u32,
        enforce_anti_false_disproof: bool,
    ) -> CoreResult<FrontierUpdateResult> {
        let max_strikes = max_strikes.max(1);
        let mut cell = match Self::get_cell(store, &update.surface_key, &update.dimension).await? {
            Some(existing) => existing,
            None => {
                Self::upsert_cell(
                    store,
                    &update.surface_key,
                    &update.dimension,
                    DEFAULT_PRIORITY,
                    false,
                    &update.author,
                )
                .await?
                .0
            }
        };

        if cell.circuit_broken {
            return Ok(FrontierUpdateResult {
                cell,
                rejected_circuit_broken: true,
                rejected_duplicate_scope: false,
                rejected_shallow_hard_close: false,
                rejected_unproven_hard_close: false,
                duplicate_scope_advisory: None,
                downgraded_to_env_error: false,
                tripped_circuit_breaker: false,
            });
        }

        let transport_drop = if let Some(log) = event_log {
            is_transport_failure_event(log, &update.evidence_event_id).await
        } else {
            false
        };

        let (mut effective_outcome, downgraded_to_env_error) = if transport_drop
            && !matches!(
                update.outcome,
                FrontierUpdateKind::EnvError | FrontierUpdateKind::Verified
            )
        {
            (FrontierUpdateKind::EnvError, true)
        } else {
            (update.outcome, false)
        };

        let mut rejected_shallow_hard_close = false;
        let mut rejected_unproven_hard_close = false;
        if effective_outcome == FrontierUpdateKind::HardClosed {
            let is_bounded = update.expandable == Some(true)
                || update.scope_descriptor.is_some()
                || update
                    .scope
                    .as_deref()
                    .is_some_and(is_bounded_subset_scope);
            let is_shallow = update.disposition != ProbeDisposition::TargetEvaluated
                || if let Some(log) = event_log {
                    is_shallow_syntax_or_gateway_error(log, &update.evidence_event_id).await
                } else {
                    false
                };
            let is_unproven = enforce_anti_false_disproof
                && !update.closure_proof.allows_hard_close();
            if is_bounded || is_shallow || is_unproven {
                effective_outcome = FrontierUpdateKind::ScopedTried;
                rejected_shallow_hard_close = is_shallow;
                rejected_unproven_hard_close = is_unproven;
            }
        }

        let mut tripped_circuit_breaker = false;
        let has_gain = !update.linked_new_facts.is_empty()
            || update.differential_signal
            || update.discovered_new_surfaces;
        let deviation_clean = update
            .deviation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let now = Utc::now();

        match effective_outcome {
            FrontierUpdateKind::Verified => {
                cell.state = FrontierCellState::Verified {
                    evidence_event_id: update.evidence_event_id.clone(),
                };
                cell.trust = FrontierTrust::Confirmed;
                cell.is_decoy_candidate = false;
                cell.consecutive_scoped_strikes = 0;
                cell.zero_gain_streak = 0;
                cell.reopen_reason = None;
            }
            FrontierUpdateKind::HardClosed => {
                cell.state = FrontierCellState::HardClosed {
                    evidence_event_id: update.evidence_event_id.clone(),
                };
                cell.closure_proof = update.closure_proof;
                cell.closure_origin = ClosureOrigin::Worker;
                cell.consecutive_scoped_strikes = 0;
                cell.zero_gain_streak = 0;
                cell.reopen_reason = None;
            }
            FrontierUpdateKind::EnvError => {
                let prev_retries = match &cell.state {
                    FrontierCellState::EnvError { retries, .. } => *retries,
                    _ => 0,
                };
                cell.state = FrontierCellState::EnvError {
                    retries: prev_retries.saturating_add(1),
                    last_event_id: (!update.evidence_event_id.trim().is_empty())
                        .then_some(update.evidence_event_id.clone()),
                };
            }
            FrontierUpdateKind::ScopedTried => {
                let descriptor_key = update
                    .scope_descriptor
                    .as_ref()
                    .filter(|d| !d.axes.is_empty())
                    .map(ScopeDescriptor::canonical_scope_key);
                let scope_opt = descriptor_key
                    .as_deref()
                    .or_else(|| {
                        update
                            .scope
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });

                if let Some(scope_key) = scope_opt {
                    let dup = check_duplicate_scope(&cell, scope_key);
                    if dup.is_duplicate {
                        if matches!(cell.state, FrontierCellState::InProgress { .. }) {
                            let mut scopes: BTreeSet<String> = cell
                                .tried_scopes
                                .iter()
                                .map(|r| r.scope_key.clone())
                                .collect();
                            scopes.insert(scope_key.to_owned());
                            let last_ev = cell
                                .tried_scopes
                                .last()
                                .map(|r| r.evidence_event_id.clone())
                                .or_else(|| dup.prior_evidence_event_id.clone())
                                .unwrap_or_else(|| update.evidence_event_id.clone());
                            cell.state = FrontierCellState::ScopedTried {
                                scopes,
                                tried_scopes: cell.tried_scopes.clone(),
                                expandable: true,
                                attempts: (cell.tried_scopes.len() as u32).max(1),
                                last_event_id: last_ev,
                            };
                            cell.updated_at = now;
                            Self::write_cell(store, &cell, &update.author).await?;
                        }
                        return Ok(FrontierUpdateResult {
                            cell,
                            rejected_circuit_broken: false,
                            rejected_duplicate_scope: true,
                            rejected_shallow_hard_close,
                            rejected_unproven_hard_close,
                            duplicate_scope_advisory: dup.advisory,
                            downgraded_to_env_error: false,
                            tripped_circuit_breaker: false,
                        });
                    }
                }

                let mut scopes: BTreeSet<String> = cell
                    .tried_scopes
                    .iter()
                    .map(|r| r.scope_key.clone())
                    .collect();
                match &cell.state {
                    FrontierCellState::ScopedTried { scopes: prev, .. } => {
                        scopes.extend(prev.iter().cloned());
                    }
                    FrontierCellState::ReopenCandidate { prior_scopes, .. } => {
                        scopes.extend(prior_scopes.iter().cloned());
                    }
                    _ => {}
                }
                let prev_attempts = match &cell.state {
                    FrontierCellState::ScopedTried { attempts, .. } => *attempts,
                    _ => cell.tried_scopes.len() as u32,
                };
                let untested_gap = update
                    .untested_gap
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(scope_key) = scope_opt {
                    scopes.insert(scope_key.to_owned());
                    cell.tried_scopes.push(TriedScopeRecord {
                        scope_key: scope_key.to_owned(),
                        evidence_event_id: update.evidence_event_id.clone(),
                        recorded_at: now,
                        differential_signal: update.differential_signal,
                        untested_gap,
                        deviation: deviation_clean.clone(),
                    });
                } else if untested_gap.is_some() || deviation_clean.is_some() {
                    let fallback_scope =
                        format!("probe_attempt_{}", prev_attempts.saturating_add(1));
                    scopes.insert(fallback_scope.clone());
                    cell.tried_scopes.push(TriedScopeRecord {
                        scope_key: fallback_scope,
                        evidence_event_id: update.evidence_event_id.clone(),
                        recorded_at: now,
                        differential_signal: update.differential_signal,
                        untested_gap,
                        deviation: deviation_clean.clone(),
                    });
                }
                let block_first_attempt_freeze = enforce_anti_false_disproof
                    && prev_attempts == 0
                    && !update.closure_proof.allows_hard_close();
                let expandable = if rejected_shallow_hard_close
                    || rejected_unproven_hard_close
                    || block_first_attempt_freeze
                {
                    true
                } else {
                    update.expandable.unwrap_or(true)
                };
                cell.state = FrontierCellState::ScopedTried {
                    scopes,
                    tried_scopes: cell.tried_scopes.clone(),
                    expandable,
                    attempts: prev_attempts.saturating_add(1),
                    last_event_id: update.evidence_event_id.clone(),
                };
                cell.reopen_reason = None;

                if has_gain {
                    cell.zero_gain_streak = 0;
                    cell.consecutive_scoped_strikes = 0;
                } else {
                    cell.zero_gain_streak = cell.zero_gain_streak.saturating_add(1);
                    cell.consecutive_scoped_strikes = cell.zero_gain_streak;
                    if cell.consecutive_scoped_strikes >= max_strikes {
                        cell.circuit_broken = true;
                        cell.circuit_break_reason = Some(format!(
                            "expansion cap reached after {} consecutive zero-gain ScopedTried attempts on ({}, {}); awaits new verified evidence to reopen",
                            cell.consecutive_scoped_strikes, cell.surface_key, cell.dimension
                        ));
                        tripped_circuit_breaker = true;
                    }
                }
            }
        }

        if let Some(dev) = deviation_clean
            && let Some(map) = cell
                .meta
                .get_or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
        {
            map.insert("last_deviation".to_owned(), Value::String(dev));
        }
        for fact_key in &update.linked_new_facts {
            let trimmed = fact_key.trim();
            if !trimmed.is_empty() {
                cell.linked_evidence_ids.insert(trimmed.to_owned());
            }
        }
        let target_host_opt = extract_target_host(&cell.surface_key);
        let auth_required_host = if update.disposition == ProbeDisposition::AuthRequired {
            let h = target_host_opt
                .clone()
                .unwrap_or_else(|| cell.path_prefix.clone());
            cell.wait_condition = WaitCondition::AwaitingHigherPrivilege {
                target_host: h.clone(),
            };
            Some(h)
        } else if update.disposition == ProbeDisposition::Unreachable {
            let h = target_host_opt
                .clone()
                .unwrap_or_else(|| cell.path_prefix.clone());
            cell.wait_condition = WaitCondition::AwaitingReachability { target_host: h };
            None
        } else {
            if matches!(
                effective_outcome,
                FrontierUpdateKind::Verified | FrontierUpdateKind::HardClosed
            ) {
                cell.wait_condition = WaitCondition::None;
            }
            None
        };

        cell.ledger_version = bump_ledger_version(store, &update.author).await?;
        if effective_outcome == FrontierUpdateKind::HardClosed {
            cell.closed_at_version = cell.ledger_version;
        }
        cell.updated_at = now;
        Self::write_cell(store, &cell, &update.author).await?;

        if let Some(host) = auth_required_host {
            let _ = boost_upstream_privilege_cells_for_waiter(
                store,
                &host,
                Some(&cell.cell_key),
                &update.author,
            )
            .await;
        }

        Ok(FrontierUpdateResult {
            cell,
            rejected_circuit_broken: false,
            rejected_duplicate_scope: false,
            rejected_shallow_hard_close,
            rejected_unproven_hard_close,
            duplicate_scope_advisory: None,
            downgraded_to_env_error,
            tripped_circuit_breaker,
        })
    }

    /// Persists the single read-side queue priority projection under [`QUEUE_SNAPSHOT_KEY`]
    /// without incrementing `ledger_version` or mutating any per-cell entry.
    pub(super) async fn write_queue_priority_snapshot(
        store: &dyn BlackboardStore,
        cells: &[FrontierCell],
        ctx: &FrontierScoringContext,
    ) -> CoreResult<QueuePrioritySnapshot> {
        let mut breakdowns = BTreeMap::new();
        for cell in cells {
            let bd = compute_priority_breakdown_with_context(cell, ctx);
            breakdowns.insert(cell.cell_key.clone(), bd);
        }
        let snapshot = QueuePrioritySnapshot {
            ledger_version: ctx.current_version,
            breakthrough_version: ctx.breakthrough_version,
            cells: breakdowns,
        };
        let entry = BlackboardEntry::new(
            QUEUE_SNAPSHOT_KEY.to_owned(),
            BlackboardLayer::Working,
            BlackboardEntryKind::Hint,
            serde_json::to_value(&snapshot)?,
            AgentId::from_string("m14-scheduler"),
        );
        store.write(entry).await?;
        Ok(snapshot)
    }

    pub async fn peek_ranked_queue(
        store: &dyn BlackboardStore,
    ) -> CoreResult<(FrontierWavePhase, Vec<(f64, FrontierCell)>)> {
        Self::peek_ranked_queue_with_options(store, false).await
    }

    pub async fn peek_ranked_queue_with_options(
        store: &dyn BlackboardStore,
        freeze_inferred: bool,
    ) -> CoreResult<(FrontierWavePhase, Vec<(f64, FrontierCell)>)> {
        let cells = Self::load_all(store).await?;
        let prefix_map = load_prefix_damping_map(store).await?;
        let evidence = load_active_evidence(store).await.unwrap_or_default();
        let assets = load_active_assets(store).await.unwrap_or_default();
        let cur_ver = current_ledger_version(store).await.unwrap_or(0);
        let ctx = FrontierScoringContext::build(&cells, &evidence, &assets, &prefix_map, cur_ver);
        let _ = Self::write_queue_priority_snapshot(store, &cells, &ctx).await;
        Ok(rank_frontier_queue_with_context(
            cells,
            &ctx,
            freeze_inferred,
        ))
    }

    pub async fn pop_top_k_with_options(
        store: &dyn BlackboardStore,
        k: usize,
        owner: &AgentId,
        freeze_inferred: bool,
    ) -> CoreResult<(FrontierWavePhase, Vec<FrontierCell>)> {
        if k == 0 {
            return Ok((FrontierWavePhase::Exhausted, Vec::new()));
        }
        let (phase, ranked) = Self::peek_ranked_queue_with_options(store, freeze_inferred).await?;
        if ranked.is_empty() {
            return Ok((FrontierWavePhase::Exhausted, Vec::new()));
        }
        let empty = std::collections::HashMap::new();
        let selected = select_host_fair_top_k(ranked, k, false, &empty);
        Ok((phase, claim_cells(store, selected, owner).await?))
    }

    /// Atomically pops a host-fair wave batch enforcing read-only concurrent `k` vs mutating
    /// serial `k = 1` for backward-compatible wave callers.
    pub async fn pop_wave_batch(
        store: &dyn BlackboardStore,
        k: usize,
        owner: &AgentId,
        freeze_inferred: bool,
    ) -> CoreResult<(FrontierWavePhase, Vec<FrontierCell>, bool)> {
        pop_fair_wave_batch(store, k, owner, freeze_inferred).await
    }

    pub async fn pop_top_k_with_phase(
        store: &dyn BlackboardStore,
        k: usize,
        owner: &AgentId,
    ) -> CoreResult<(FrontierWavePhase, Vec<FrontierCell>)> {
        Self::pop_top_k_with_options(store, k, owner, false).await
    }

    pub async fn pop_top_k(
        store: &dyn BlackboardStore,
        k: usize,
        owner: &AgentId,
    ) -> CoreResult<Vec<FrontierCell>> {
        let (_, popped) = Self::pop_top_k_with_phase(store, k, owner).await?;
        Ok(popped)
    }

    pub async fn high_priority_remaining(
        store: &dyn BlackboardStore,
    ) -> CoreResult<Vec<FrontierCell>> {
        let cells = Self::load_all(store).await?;
        let prefix_map = load_prefix_damping_map(store).await?;
        let evidence = load_active_evidence(store).await.unwrap_or_default();
        let assets = load_active_assets(store).await.unwrap_or_default();
        let cur_ver = current_ledger_version(store).await.unwrap_or(0);
        let ctx = FrontierScoringContext::build(&cells, &evidence, &assets, &prefix_map, cur_ver);
        let mut remaining: Vec<(f64, FrontierCell)> = cells
            .into_iter()
            .filter(FrontierCell::is_high_priority_remaining)
            .map(|c| {
                let s = compute_priority_breakdown_with_context(&c, &ctx).effective_priority;
                (s, c)
            })
            .collect();
        remaining.sort_by(|(sa, ca), (sb, cb)| {
            sb.total_cmp(sa)
                .then_with(|| fnv1a_64(&ca.cell_key).cmp(&fnv1a_64(&cb.cell_key)))
        });
        Ok(remaining.into_iter().map(|(_, c)| c).collect())
    }

    pub async fn expandable_scoped_remaining(
        store: &dyn BlackboardStore,
    ) -> CoreResult<Vec<FrontierCell>> {
        let cells = Self::load_all(store).await?;
        let prefix_map = load_prefix_damping_map(store).await?;
        let evidence = load_active_evidence(store).await.unwrap_or_default();
        let assets = load_active_assets(store).await.unwrap_or_default();
        let cur_ver = current_ledger_version(store).await.unwrap_or(0);
        let ctx = FrontierScoringContext::build(&cells, &evidence, &assets, &prefix_map, cur_ver);
        let mut expandable: Vec<(f64, FrontierCell)> = cells
            .into_iter()
            .filter(|c| {
                c.effective_trust() == FrontierTrust::Confirmed && is_expandable_scoped_cell(c)
            })
            .map(|c| {
                let s = compute_priority_breakdown_with_context(&c, &ctx).effective_priority;
                (s, c)
            })
            .collect();
        expandable.sort_by(|(sa, ca), (sb, cb)| {
            sb.total_cmp(sa)
                .then_with(|| fnv1a_64(&ca.cell_key).cmp(&fnv1a_64(&cb.cell_key)))
        });
        Ok(expandable.into_iter().map(|(_, c)| c).collect())
    }

    pub async fn summary(store: &dyn BlackboardStore) -> CoreResult<FrontierSummary> {
        super::scheduler::summarize_frontier_matrix(store).await
    }
}

pub async fn load_frontier_summary(store: &dyn BlackboardStore) -> CoreResult<FrontierSummary> {
    FrontierMatrix::summary(store).await
}
