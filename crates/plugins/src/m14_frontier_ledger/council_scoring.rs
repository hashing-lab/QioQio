//! Multi-Model Council contribution attribution, outcome tracking, and domain-agnostic scoring.
//!
//! Tracks each `(model, role)` consultant seat across council rounds, Lead adjudication, and
//! downstream cold-worker execution outcomes without introducing any domain-specific heuristics
//! or bumping `frontier/meta/ledger_version`.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreResult,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;

use super::governance::is_entry_stale;
use super::ledger::{EVIDENCE_KEY_PREFIX, EvidenceKind, EvidenceRecord};
use super::matrix::deserialize_opt_string_or_first;
use super::policy::normalize_surface_identity;

/// Blackboard key storing the persisted multi-model council contribution scoreboard.
///
/// Updates strictly preserve `frontier/meta/ledger_version` (same policy as `queue_snapshot`
/// and `synth_cadence`) so telemetry writes never trigger spurious Synthesizer runs.
pub const COUNCIL_SCOREBOARD_KEY: &str = "frontier/meta/council_scoreboard";

/// `FrontierCell.meta` key storing the typed [`ConsultantOrigin`] provenance payload.
pub const ORIGIN_CONSULTANT_META_KEY: &str = "origin_consultant";

const SCOREBOARD_SCHEMA_VERSION: u32 = 1;
const MAX_RECENT_EVENTS: usize = 32;
const MAX_SCORED_ATTRIBUTIONS: usize = 256;

/// Stable two-tier identity for one council seat during a DeepReplan round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CouncilSeatMeta {
    /// Short prompt-facing seat label (e.g. `"council-1"`).
    pub seat_id: String,
    /// Upstream model identifier (e.g. `"glm-5.4"`).
    pub model: String,
    /// Assigned cognitive role slug (e.g. `"clean_room_constructor"`).
    pub role: String,
    /// Shuffle-safe canonical scoreboard key `"{model}@{role}"`.
    pub seat_key: String,
}

impl CouncilSeatMeta {
    pub fn new(
        seat_id: impl Into<String>,
        model: impl Into<String>,
        role: impl Into<String>,
    ) -> Self {
        let seat_id = seat_id.into().trim().to_owned();
        let model = model.into().trim().to_owned();
        let role = role.into().trim().to_owned();
        let seat_key = format!("{model}@{role}");
        Self {
            seat_id,
            model,
            role,
            seat_key,
        }
    }
}

/// Typed provenance payload persisted inside `FrontierCell.meta["origin_consultant"]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsultantOrigin {
    pub seat_id: String,
    pub model: String,
    pub role: String,
    pub seat_key: String,
    pub round_seq: u64,
    pub attribution_id: String,
}

impl ConsultantOrigin {
    pub fn from_seat(seat: &CouncilSeatMeta, round_seq: u64, target_hint: &str) -> Self {
        Self {
            seat_id: seat.seat_id.clone(),
            model: seat.model.clone(),
            role: seat.role.clone(),
            seat_key: seat.seat_key.clone(),
            round_seq,
            attribution_id: mint_attribution_id(round_seq, &seat.seat_id, target_hint),
        }
    }
}

/// Lead Synthesizer adjudication verdict for one council seat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CouncilVerdict {
    Adopted,
    RejectedDuplicate,
    RejectedContradictsEvidence,
    #[default]
    Noted,
}

impl<'de> Deserialize<'de> for CouncilVerdict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Option::<Value>::deserialize(deserializer)?;
        let text = match raw {
            Some(Value::String(s)) => s,
            Some(Value::Array(arr)) => arr
                .into_iter()
                .find_map(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            _ => return Ok(Self::Noted),
        };
        Ok(Self::from_lenient_str(&text))
    }
}

impl CouncilVerdict {
    pub fn from_lenient_str(raw: &str) -> Self {
        let norm = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match norm.as_str() {
            "adopt" | "adopted" | "accepted" | "accept" => Self::Adopted,
            "duplicate" | "rejected_duplicate" | "dup" | "redundant" => Self::RejectedDuplicate,
            "contradicts_evidence"
            | "rejected_contradicts_evidence"
            | "contradicted"
            | "contradiction"
            | "hallucination"
            | "rejected_hallucination" => Self::RejectedContradictsEvidence,
            _ => Self::Noted,
        }
    }
}

/// Optional compact adjudication op emitted by the Lead Synthesizer per council seat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CouncilAdjudicationOp {
    #[serde(alias = "label", alias = "consultant", alias = "origin_consultant")]
    pub seat: String,
    #[serde(default, alias = "status", alias = "decision")]
    pub verdict: CouncilVerdict,
    #[serde(
        default,
        alias = "note",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_first"
    )]
    pub reason: Option<String>,
}

/// Availability & latency telemetry for one seat in a completed council round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CouncilRoundSeatOutcome {
    pub seat: CouncilSeatMeta,
    pub ok: bool,
    pub latency_ms: u64,
    pub output_chars: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
}

/// Observed downstream outcome when a Worker finishes probing an attributed cell.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerOutcomeAttribution {
    pub surface: String,
    pub facts_added: usize,
    pub has_gain: bool,
    pub breakthrough: bool,
    pub elapsed_secs: f64,
    pub env_error: bool,
}

/// Readiness gate preventing cold-start or `EnvError`-only seats from false penalties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoreStatus {
    Scored,
    #[default]
    InsufficientData,
}

/// Aggregated counters and explainable L1/L2/L3/Misdirection scores for one `(model, role)` seat.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CouncilSeatScore {
    pub seat_key: String,
    pub seat_id: String,
    pub model: String,
    pub role: String,
    pub rounds_invoked: u64,
    pub rounds_ok: u64,
    pub rounds_failed: u64,
    pub total_latency_ms: u64,
    pub total_output_chars: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub adopted_ops: u64,
    pub rejected_duplicate: u64,
    pub rejected_contradicts_evidence: u64,
    pub noted_only: u64,
    pub executed_slices: u64,
    pub yield_slices: u64,
    pub facts_added_total: u64,
    pub breakthrough_slices: u64,
    pub misdirection_slices: u64,
    pub misdirection_secs: f64,
    pub executed_secs_total: f64,
    pub env_error_slices: u64,
    pub status: ScoreStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yield_rate_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l1_non_redundancy: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2_grounding: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l3_outcome_lift: Option<f64>,
    pub misdirection_penalty: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_score: Option<f64>,
}

impl CouncilSeatScore {
    fn from_meta(meta: &CouncilSeatMeta) -> Self {
        Self {
            seat_key: meta.seat_key.clone(),
            seat_id: meta.seat_id.clone(),
            model: meta.model.clone(),
            role: meta.role.clone(),
            ..Self::default()
        }
    }

    /// Recomputes readiness status and explainable L1/L2/L3/Misdirection metrics from raw counters.
    pub fn recompute(&mut self) {
        let ready = self.executed_slices >= 1
            || self.rejected_contradicts_evidence >= 1
            || (self.adopted_ops == 0 && self.rejected_duplicate >= 2);
        self.status = if ready {
            ScoreStatus::Scored
        } else {
            ScoreStatus::InsufficientData
        };

        let l1_denom = self.adopted_ops.saturating_add(self.rejected_duplicate);
        self.l1_non_redundancy = (l1_denom > 0)
            .then(|| round3(self.adopted_ops as f64 / l1_denom as f64));
        let l1_pts = 15.0 * self.l1_non_redundancy.unwrap_or(0.0);
        let dup_pen = (5.0 * self.rejected_duplicate as f64).min(20.0);

        let l2_denom = self
            .rounds_ok
            .saturating_add(2u64.saturating_mul(self.rejected_contradicts_evidence));
        self.l2_grounding = (l2_denom > 0)
            .then(|| round3(self.rounds_ok as f64 / l2_denom as f64));
        let halluc_pen = (15.0 * self.rejected_contradicts_evidence as f64).min(45.0);

        let (yield_rate_pct, l3_pts, l3_lift) = if self.executed_slices > 0 {
            let yr = self.yield_slices as f64 / self.executed_slices as f64;
            let pts = 45.0 * yr + (25.0 * self.breakthrough_slices as f64).min(40.0);
            (Some(round1(yr * 100.0)), pts, Some(round3(pts / 85.0)))
        } else {
            (None, 0.0, None)
        };
        self.yield_rate_pct = yield_rate_pct;
        self.l3_outcome_lift = l3_lift;

        let misdir_pen = (4.0 * self.misdirection_slices as f64
            + 6.0 * (self.misdirection_secs.max(0.0) / 60.0))
            .min(40.0);
        self.misdirection_penalty = round1(misdir_pen);

        self.net_score = if ready {
            let raw = l3_pts + l1_pts - dup_pen - halluc_pen - misdir_pen;
            Some(round1(raw.clamp(-100.0, 100.0)))
        } else {
            None
        };
    }
}

/// Recent audit trail event recorded on the scoreboard (capped at [`MAX_RECENT_EVENTS`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CouncilScoreEvent {
    pub kind: String,
    pub seat_key: String,
    pub round_seq: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub surface: String,
    pub detail: String,
    pub recorded_at: DateTime<Utc>,
}

/// Persisted per-challenge council contribution scoreboard.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CouncilScoreboard {
    pub schema_version: u32,
    pub total_rounds: u64,
    #[serde(default)]
    pub seats: BTreeMap<String, CouncilSeatScore>,
    #[serde(default)]
    pub recent_events: Vec<CouncilScoreEvent>,
    #[serde(default)]
    pub scored_attributions: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

impl Default for CouncilScoreboard {
    fn default() -> Self {
        Self {
            schema_version: SCOREBOARD_SCHEMA_VERSION,
            total_rounds: 0,
            seats: BTreeMap::new(),
            recent_events: Vec::new(),
            scored_attributions: Vec::new(),
            updated_at: Utc::now(),
        }
    }
}

impl CouncilScoreboard {
    fn ensure_seat(&mut self, meta: &CouncilSeatMeta) -> &mut CouncilSeatScore {
        let entry = self
            .seats
            .entry(meta.seat_key.clone())
            .or_insert_with(|| CouncilSeatScore::from_meta(meta));
        if !meta.seat_id.is_empty() {
            entry.seat_id = meta.seat_id.clone();
        }
        entry
    }

    fn push_event(&mut self, event: CouncilScoreEvent) {
        self.recent_events.push(event);
        if self.recent_events.len() > MAX_RECENT_EVENTS {
            let excess = self.recent_events.len() - MAX_RECENT_EVENTS;
            self.recent_events.drain(..excess);
        }
    }

    /// Stage (a): records one completed council fanout round and returns the new `round_seq`.
    pub fn record_council_round(&mut self, outcomes: &[CouncilRoundSeatOutcome]) -> u64 {
        self.total_rounds = self.total_rounds.saturating_add(1);
        let round_seq = self.total_rounds;
        for out in outcomes {
            let seat = self.ensure_seat(&out.seat);
            seat.rounds_invoked = seat.rounds_invoked.saturating_add(1);
            if out.ok {
                seat.rounds_ok = seat.rounds_ok.saturating_add(1);
            } else {
                seat.rounds_failed = seat.rounds_failed.saturating_add(1);
            }
            seat.total_latency_ms = seat.total_latency_ms.saturating_add(out.latency_ms);
            seat.total_output_chars = seat.total_output_chars.saturating_add(out.output_chars);
            seat.input_tokens = seat.input_tokens.saturating_add(out.input_tokens);
            seat.output_tokens = seat.output_tokens.saturating_add(out.output_tokens);
            seat.cached_tokens = seat.cached_tokens.saturating_add(out.cached_tokens);
            seat.recompute();
        }
        self.updated_at = Utc::now();
        round_seq
    }

    /// Stage (b): records Lead DeepReplan adopted counts & explicit per-seat adjudication ops.
    pub fn record_lead_adjudication(
        &mut self,
        round_seq: u64,
        active_seats: &[CouncilSeatMeta],
        effective_adopted_by_seat: &BTreeMap<String, u64>,
        adjudications: &[CouncilAdjudicationOp],
    ) {
        let mut seen_verdicts: HashSet<(String, CouncilVerdict)> = HashSet::new();
        let mut explicit_adopted_seats: HashSet<String> = HashSet::new();

        for op in adjudications {
            let Some(seat_meta) = resolve_consultant_ref(&op.seat, active_seats) else {
                continue;
            };
            if !seen_verdicts.insert((seat_meta.seat_key.clone(), op.verdict)) {
                continue;
            }
            let tagged_count = effective_adopted_by_seat
                .get(&seat_meta.seat_key)
                .copied()
                .unwrap_or(0);
            match op.verdict {
                CouncilVerdict::Adopted => {
                    explicit_adopted_seats.insert(seat_meta.seat_key.clone());
                }
                CouncilVerdict::RejectedDuplicate => {
                    let seat = self.ensure_seat(seat_meta);
                    seat.rejected_duplicate = seat.rejected_duplicate.saturating_add(1);
                    seat.recompute();
                    self.push_event(CouncilScoreEvent {
                        kind: "rejected_duplicate".to_owned(),
                        seat_key: seat_meta.seat_key.clone(),
                        round_seq,
                        surface: String::new(),
                        detail: op
                            .reason
                            .clone()
                            .unwrap_or_else(|| "duplicate proposal".to_owned()),
                        recorded_at: Utc::now(),
                    });
                }
                CouncilVerdict::RejectedContradictsEvidence => {
                    let seat = self.ensure_seat(seat_meta);
                    seat.rejected_contradicts_evidence =
                        seat.rejected_contradicts_evidence.saturating_add(1);
                    seat.recompute();
                    self.push_event(CouncilScoreEvent {
                        kind: "rejected_contradicts_evidence".to_owned(),
                        seat_key: seat_meta.seat_key.clone(),
                        round_seq,
                        surface: String::new(),
                        detail: op
                            .reason
                            .clone()
                            .unwrap_or_else(|| "contradicts observed evidence".to_owned()),
                        recorded_at: Utc::now(),
                    });
                }
                CouncilVerdict::Noted => {
                    if tagged_count == 0 {
                        let seat = self.ensure_seat(seat_meta);
                        seat.noted_only = seat.noted_only.saturating_add(1);
                        seat.recompute();
                    }
                }
            }
        }

        // Apply effective adopted ops (avoiding double-count when both slice tags & `adopted` op exist).
        for seat_meta in active_seats {
            let tagged = effective_adopted_by_seat
                .get(&seat_meta.seat_key)
                .copied()
                .unwrap_or(0);
            let add = if explicit_adopted_seats.contains(&seat_meta.seat_key) {
                tagged.max(1)
            } else {
                tagged
            };
            if add > 0 {
                let seat = self.ensure_seat(seat_meta);
                seat.adopted_ops = seat.adopted_ops.saturating_add(add);
                seat.recompute();
                self.push_event(CouncilScoreEvent {
                    kind: "adopted".to_owned(),
                    seat_key: seat_meta.seat_key.clone(),
                    round_seq,
                    surface: String::new(),
                    detail: format!("+{add} op(s) adopted"),
                    recorded_at: Utc::now(),
                });
            }
        }

        self.updated_at = Utc::now();
    }

    /// Stage (c): records downstream worker outcome for one attributed cell, idempotent by
    /// `origin.attribution_id`. Returns `true` when applied (false if duplicate).
    pub fn record_worker_outcome(
        &mut self,
        origin: &ConsultantOrigin,
        outcome: &WorkerOutcomeAttribution,
    ) -> bool {
        let meta = CouncilSeatMeta {
            seat_id: origin.seat_id.clone(),
            model: origin.model.clone(),
            role: origin.role.clone(),
            seat_key: origin.seat_key.clone(),
        };

        if outcome.env_error {
            let seat = self.ensure_seat(&meta);
            seat.env_error_slices = seat.env_error_slices.saturating_add(1);
            seat.recompute();
            self.updated_at = Utc::now();
            return true;
        }

        if !origin.attribution_id.is_empty()
            && self
                .scored_attributions
                .iter()
                .any(|id| id == &origin.attribution_id)
        {
            return false;
        }

        let elapsed = outcome.elapsed_secs.max(0.0);
        let seat = self.ensure_seat(&meta);
        seat.executed_slices = seat.executed_slices.saturating_add(1);
        seat.executed_secs_total = round1(seat.executed_secs_total + elapsed);
        seat.facts_added_total = seat.facts_added_total.saturating_add(outcome.facts_added as u64);
        if outcome.has_gain {
            seat.yield_slices = seat.yield_slices.saturating_add(1);
        } else {
            seat.misdirection_slices = seat.misdirection_slices.saturating_add(1);
            seat.misdirection_secs = round1(seat.misdirection_secs + elapsed);
        }
        if outcome.breakthrough {
            seat.breakthrough_slices = seat.breakthrough_slices.saturating_add(1);
        }
        seat.recompute();

        if !origin.attribution_id.is_empty() {
            self.scored_attributions.push(origin.attribution_id.clone());
            if self.scored_attributions.len() > MAX_SCORED_ATTRIBUTIONS {
                let excess = self.scored_attributions.len() - MAX_SCORED_ATTRIBUTIONS;
                self.scored_attributions.drain(..excess);
            }
        }
        self.push_event(CouncilScoreEvent {
            kind: "worker_outcome".to_owned(),
            seat_key: origin.seat_key.clone(),
            round_seq: origin.round_seq,
            surface: outcome.surface.clone(),
            detail: format!(
                "+{} facts, gain={}, breakthrough={}, {:.1}s",
                outcome.facts_added, outcome.has_gain, outcome.breakthrough, elapsed
            ),
            recorded_at: Utc::now(),
        });
        self.updated_at = Utc::now();
        true
    }
}

/// Fault-tolerant resolver mapping a Lead-emitted consultant reference (seat label, `model@role`,
/// unique model name, unique role name, or composite token like `"council-1 (glm-5.4)"`) onto one
/// active [`CouncilSeatMeta`]. Returns `None` for Lead-authored or unknown tags (never fails).
pub fn resolve_consultant_ref<'a>(
    raw: &str,
    active_seats: &'a [CouncilSeatMeta],
) -> Option<&'a CouncilSeatMeta> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "lead" | "self" | "none" | "null" | "synthesizer" | "n/a"
        )
    {
        return None;
    }

    let match_exact = |needle: &str| -> Option<&'a CouncilSeatMeta> {
        if let Some(s) = active_seats
            .iter()
            .find(|s| s.seat_id.eq_ignore_ascii_case(needle))
        {
            return Some(s);
        }
        if let Some(s) = active_seats
            .iter()
            .find(|s| s.seat_key.eq_ignore_ascii_case(needle))
        {
            return Some(s);
        }
        let model_matches: Vec<&CouncilSeatMeta> = active_seats
            .iter()
            .filter(|s| s.model.eq_ignore_ascii_case(needle))
            .collect();
        if model_matches.len() == 1 {
            return Some(model_matches[0]);
        }
        let role_matches: Vec<&CouncilSeatMeta> = active_seats
            .iter()
            .filter(|s| s.role.eq_ignore_ascii_case(needle))
            .collect();
        if role_matches.len() == 1 {
            return Some(role_matches[0]);
        }
        None
    };

    if let Some(found) = match_exact(trimmed) {
        return Some(found);
    }

    // Composite token fallback: split on whitespace / '(' / ':' / '/' / '[' and retry leading token.
    let lead_tok = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | ':' | '/' | ','))
        .find(|s| !s.is_empty())?;
    if !lead_tok.eq_ignore_ascii_case(trimmed) {
        return match_exact(lead_tok);
    }
    None
}

/// Mints a deterministic, compact idempotency key for one attributed op.
pub fn mint_attribution_id(round_seq: u64, seat_id: &str, target_hint: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut h = OFFSET;
    for b in format!("{round_seq}\0{seat_id}\0{target_hint}").as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(PRIME);
    }
    let hex = format!("{h:016x}");
    format!("r{round_seq}:{seat_id}:{}", &hex[..8])
}

/// Loads the persisted [`CouncilScoreboard`] from the Blackboard (defaulting cleanly if absent).
pub async fn load_council_scoreboard(store: &dyn BlackboardStore) -> CoreResult<CouncilScoreboard> {
    let Some(entry) = store.read(COUNCIL_SCOREBOARD_KEY).await? else {
        return Ok(CouncilScoreboard::default());
    };
    Ok(serde_json::from_value(entry.value).unwrap_or_default())
}

/// Persists [`CouncilScoreboard`] atomically WITHOUT bumping `frontier/meta/ledger_version`.
pub async fn save_council_scoreboard(
    store: &dyn BlackboardStore,
    board: &CouncilScoreboard,
    author: &AgentId,
) -> CoreResult<()> {
    let val = serde_json::to_value(board).unwrap_or(Value::Null);
    store
        .write(BlackboardEntry::new(
            COUNCIL_SCOREBOARD_KEY.to_owned(),
            BlackboardLayer::Working,
            BlackboardEntryKind::Fact,
            val,
            author.clone(),
        ))
        .await?;
    Ok(())
}

/// Concurrency-safe check whether this specific Worker Slot emitted a fresh active
/// `InterestingPrimitive` or `Deliverable` evidence record after `pre_ledger_version`.
pub async fn has_slot_breakthrough_evidence(
    store: &dyn BlackboardStore,
    pre_ledger_version: u64,
    evidence_event_id: &str,
    surface_key: &str,
) -> CoreResult<bool> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(EVIDENCE_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let target_stem = normalize_surface_identity(surface_key);
    let ev_needle = evidence_event_id.trim();

    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        let Ok(rec) = serde_json::from_value::<EvidenceRecord>(entry.value) else {
            continue;
        };
        if !rec.status.eq_ignore_ascii_case("active")
            || rec.ledger_version <= pre_ledger_version
            || !matches!(
                rec.kind,
                EvidenceKind::InterestingPrimitive | EvidenceKind::Deliverable
            )
        {
            continue;
        }
        if !ev_needle.is_empty() && rec.evidence_event_id.trim() == ev_needle {
            return Ok(true);
        }
        if let Some(ref ts) = rec.target_surface
            && !target_stem.is_empty()
            && normalize_surface_identity(ts) == target_stem
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(test)]
#[path = "council_scoring_tests.rs"]
mod tests;
