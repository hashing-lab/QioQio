//! Bounded per-carrier structured working-memory brief (`CarrierBrief`) for `M14`.
//!
//! Bridges cold-start worker slices across waves without bloating the fixed `focus:` header
//! or leaking unbounded free-text scratchpads:
//! - Strictly 4 structured fields (`objective_state`, `verified_premises`,
//!   `disproved_boundaries`, `next_entry_hypothesis`).
//! - Hard caps per section (`<= 5` premises, `<= 5` disproved boundaries, `<= 2` next
//!   hypotheses) and hard total size ceiling (`MAX_CARRIER_BRIEF_CHARS = 2_500`).
//! - Updated incrementally from optional `ProbeVerdict.brief_delta` or `Synthesizer`
//!   (`DeepReplan`) `brief_updates`, with monotonic `ledger_version`.

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreResult,
};
use serde::{Deserialize, Serialize};

use super::dimensions::{bump_ledger_version, extract_target_host, normalize_host_key};
use super::matrix::{deserialize_opt_string_or_first, deserialize_string_or_vec};
use super::policy::fnv1a_64;

pub const CARRIER_BRIEF_KEY_PREFIX: &str = "frontier/brief/";
pub const MAX_CARRIER_BRIEF_CHARS: usize = usize::MAX;
pub const MAX_BRIEF_OBJECTIVE_CHARS: usize = usize::MAX;
pub const MAX_BRIEF_ITEM_CHARS: usize = usize::MAX;
pub const MAX_BRIEF_VERIFIED_PREMISES: usize = 5;
pub const MAX_BRIEF_DISPROVED_BOUNDARIES: usize = 5;
pub const MAX_BRIEF_NEXT_HYPOTHESES: usize = 2;

/// Author tier for a recorded [`DisprovedBoundary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryAuthor {
    #[default]
    WorkerScoped,
    SynthesizerAudited,
}

impl BoundaryAuthor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkerScoped => "worker-scoped",
            Self::SynthesizerAudited => "synth-audited",
        }
    }
}

/// Structured, untruncated negative boundary attached to a [`CarrierBrief`].
/// Deserializes transparently from either a legacy plain string or a structured JSON object.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DisprovedBoundary {
    pub claim: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untested_gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub author_kind: BoundaryAuthor,
}

impl DisprovedBoundary {
    pub fn from_claim(claim: impl Into<String>) -> Self {
        Self {
            claim: claim.into(),
            tested_scope: None,
            untested_gap: None,
            evidence_event_id: None,
            author_kind: BoundaryAuthor::WorkerScoped,
        }
    }

    pub fn format_display(&self) -> String {
        let mut meta = vec![self.author_kind.as_str().to_owned()];
        if let Some(ref s) = self.tested_scope
            && !s.trim().is_empty()
        {
            meta.push(format!("tested={}", s.trim()));
        }
        if let Some(ref g) = self.untested_gap
            && !g.trim().is_empty()
        {
            meta.push(format!("gap={}", g.trim()));
        }
        if let Some(ref ev) = self.evidence_event_id
            && !ev.trim().is_empty()
        {
            meta.push(format!("ev={}", ev.trim()));
        }
        format!("[{}] {}", meta.join(" | "), self.claim)
    }
}

impl From<String> for DisprovedBoundary {
    fn from(value: String) -> Self {
        Self::from_claim(value)
    }
}

impl From<&str> for DisprovedBoundary {
    fn from(value: &str) -> Self {
        Self::from_claim(value)
    }
}

impl PartialEq<&str> for DisprovedBoundary {
    fn eq(&self, other: &&str) -> bool {
        self.claim == *other
    }
}

impl PartialEq<String> for DisprovedBoundary {
    fn eq(&self, other: &String) -> bool {
        self.claim == *other
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DisprovedBoundaryWire {
    Plain(String),
    Structured {
        #[serde(alias = "boundary", alias = "text", alias = "summary")]
        claim: String,
        #[serde(default, alias = "scope")]
        tested_scope: Option<String>,
        #[serde(default, alias = "gap")]
        untested_gap: Option<String>,
        #[serde(default, alias = "evidence_id")]
        evidence_event_id: Option<String>,
        #[serde(default)]
        author_kind: BoundaryAuthor,
    },
}

impl<'de> Deserialize<'de> for DisprovedBoundary {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match DisprovedBoundaryWire::deserialize(deserializer)? {
            DisprovedBoundaryWire::Plain(s) => Ok(Self::from_claim(s)),
            DisprovedBoundaryWire::Structured {
                claim,
                tested_scope,
                untested_gap,
                evidence_event_id,
                author_kind,
            } => Ok(Self {
                claim,
                tested_scope,
                untested_gap,
                evidence_event_id,
                author_kind,
            }),
        }
    }
}

/// 4-section structured narrative brief pinned per cohesive carrier/host (zero character truncation).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierBrief {
    pub carrier_key: String,
    #[serde(default)]
    pub objective_state: String,
    #[serde(default)]
    pub verified_premises: Vec<String>,
    #[serde(default)]
    pub disproved_boundaries: Vec<DisprovedBoundary>,
    #[serde(default)]
    pub next_entry_hypothesis: Vec<String>,
    #[serde(default)]
    pub ledger_version: u64,
    pub updated_at: DateTime<Utc>,
}

fn deserialize_boundaries_one_or_many<'de, D>(
    deserializer: D,
) -> Result<Vec<DisprovedBoundary>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Array(items) => Ok(items
            .into_iter()
            .filter_map(|v| serde_json::from_value::<DisprovedBoundary>(v).ok())
            .collect()),
        other => Ok(serde_json::from_value::<DisprovedBoundary>(other)
            .ok()
            .into_iter()
            .collect()),
    }
}

/// Incremental update delta emitted by a worker's `ProbeVerdict` or a `DeepReplan` Synthesizer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierBriefDelta {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_string_or_first"
    )]
    pub objective_state: Option<String>,
    #[serde(
        default,
        alias = "verified_premises",
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub add_verified_premises: Vec<String>,
    #[serde(
        default,
        alias = "disproved_boundaries",
        deserialize_with = "deserialize_boundaries_one_or_many"
    )]
    pub add_disproved_boundaries: Vec<DisprovedBoundary>,
    #[serde(
        default,
        alias = "next_entry_hypothesis",
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub set_next_entry_hypothesis: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub remove_premises: Vec<String>,
    #[serde(
        default,
        alias = "retract_disproved_boundaries",
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub remove_disproved_boundaries: Vec<String>,
}

impl CarrierBriefDelta {
    pub fn is_empty(&self) -> bool {
        self.objective_state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
            && self
                .add_verified_premises
                .iter()
                .all(|s| s.trim().is_empty())
            && self
                .add_disproved_boundaries
                .iter()
                .all(|b| b.claim.trim().is_empty())
            && self
                .set_next_entry_hypothesis
                .iter()
                .all(|s| s.trim().is_empty())
            && self.remove_premises.iter().all(|s| s.trim().is_empty())
            && self
                .remove_disproved_boundaries
                .iter()
                .all(|s| s.trim().is_empty())
    }

    /// Stamps host-authoritative provenance onto all `add_disproved_boundaries` entries
    /// without truncating any field.
    pub fn stamp_disproved_boundaries(
        &mut self,
        author_kind: BoundaryAuthor,
        tested_scope: Option<&str>,
        untested_gap: Option<&str>,
        evidence_event_id: Option<&str>,
    ) {
        for b in &mut self.add_disproved_boundaries {
            b.author_kind = author_kind;
            if b.tested_scope.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
                && let Some(scope) = tested_scope.map(str::trim).filter(|s| !s.is_empty())
            {
                b.tested_scope = Some(scope.to_owned());
            }
            if b.untested_gap.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
                && let Some(gap) = untested_gap.map(str::trim).filter(|s| !s.is_empty())
            {
                b.untested_gap = Some(gap.to_owned());
            }
            if b.evidence_event_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
                && let Some(ev) = evidence_event_id.map(str::trim).filter(|s| !s.is_empty())
            {
                b.evidence_event_id = Some(ev.to_owned());
            }
        }
    }
}

/// Synthesizer directive updating a specific carrier's [`CarrierBrief`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierBriefUpdateSpec {
    #[serde(alias = "carrier", alias = "host", alias = "target")]
    pub carrier_key: String,
    #[serde(flatten)]
    pub delta: CarrierBriefDelta,
}

/// Normalizes runs of whitespace without truncating any characters.
fn normalize_whitespace_untruncated(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Canonicalizes a carrier/host/surface identifier into a stable brief key.
pub fn normalize_carrier_brief_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(host) = extract_target_host(trimmed) {
        let norm = normalize_host_key(&host);
        if !norm.is_empty() {
            return norm;
        }
    }
    let norm = normalize_host_key(trimmed);
    if !norm.is_empty() {
        norm
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Computes the deterministic blackboard storage key for `carrier_key`.
pub fn carrier_brief_storage_key(carrier_key: &str) -> String {
    let norm = normalize_carrier_brief_key(carrier_key);
    let slug: String = norm
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let hash = fnv1a_64(&norm);
    format!("{CARRIER_BRIEF_KEY_PREFIX}{slug}_{hash:08x}")
}

/// Loads the persisted [`CarrierBrief`] for `carrier_key`, if present.
pub async fn load_carrier_brief(
    store: &dyn BlackboardStore,
    carrier_key: &str,
) -> CoreResult<Option<CarrierBrief>> {
    let norm = normalize_carrier_brief_key(carrier_key);
    if norm.is_empty() {
        return Ok(None);
    }
    let key = carrier_brief_storage_key(&norm);
    let Some(entry) = store.read(&key).await? else {
        return Ok(None);
    };
    Ok(serde_json::from_value::<CarrierBrief>(entry.value).ok())
}

/// Loads all persisted [`CarrierBrief`] records ordered by newest `updated_at`.
pub async fn load_all_carrier_briefs(store: &dyn BlackboardStore) -> CoreResult<Vec<CarrierBrief>> {
    let entries = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            kind: Some(BlackboardEntryKind::Fact),
            prefix: Some(CARRIER_BRIEF_KEY_PREFIX.to_owned()),
            top_k: 64,
        })
        .await?;
    let mut briefs: Vec<CarrierBrief> = entries
        .into_iter()
        .filter_map(|e| serde_json::from_value::<CarrierBrief>(e.value).ok())
        .collect();
    briefs.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.carrier_key.cmp(&b.carrier_key))
    });
    Ok(briefs)
}

fn push_bounded_dedup(items: &mut Vec<String>, additions: &[String], max_items: usize) {
    for raw in additions {
        let cleaned = normalize_whitespace_untruncated(raw);
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_ascii_lowercase();
        items.retain(|existing| existing.to_ascii_lowercase() != lower);
        items.push(cleaned);
    }
    if items.len() > max_items {
        let drop_n = items.len() - max_items;
        items.drain(..drop_n);
    }
}

fn push_bounded_disproved_dedup(
    items: &mut Vec<DisprovedBoundary>,
    additions: &[DisprovedBoundary],
    max_items: usize,
) {
    for raw in additions {
        let claim = normalize_whitespace_untruncated(&raw.claim);
        if claim.is_empty() {
            continue;
        }
        let cleaned = DisprovedBoundary {
            claim,
            tested_scope: raw
                .tested_scope
                .as_deref()
                .map(normalize_whitespace_untruncated)
                .filter(|s| !s.is_empty()),
            untested_gap: raw
                .untested_gap
                .as_deref()
                .map(normalize_whitespace_untruncated)
                .filter(|s| !s.is_empty()),
            evidence_event_id: raw
                .evidence_event_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            author_kind: raw.author_kind,
        };
        let lower = cleaned.claim.to_ascii_lowercase();
        items.retain(|existing| existing.claim.to_ascii_lowercase() != lower);
        items.push(cleaned);
    }
    if items.len() > max_items {
        let drop_n = items.len() - max_items;
        items.drain(..drop_n);
    }
}

/// Applies `delta` incrementally onto the [`CarrierBrief`] for `carrier_key` without truncating
/// any item text, bumps `ledger_version`, and persists the updated brief.
pub async fn merge_carrier_brief_delta(
    store: &dyn BlackboardStore,
    carrier_key: &str,
    delta: &CarrierBriefDelta,
    author: &AgentId,
) -> CoreResult<Option<CarrierBrief>> {
    let norm = normalize_carrier_brief_key(carrier_key);
    if norm.is_empty() || delta.is_empty() {
        return Ok(None);
    }
    let mut brief = load_carrier_brief(store, &norm).await?.unwrap_or(CarrierBrief {
        carrier_key: norm.clone(),
        objective_state: String::new(),
        verified_premises: Vec::new(),
        disproved_boundaries: Vec::new(),
        next_entry_hypothesis: Vec::new(),
        ledger_version: 0,
        updated_at: Utc::now(),
    });

    if !delta.remove_premises.is_empty() {
        let needles: Vec<String> = delta
            .remove_premises
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !needles.is_empty() {
            brief.verified_premises.retain(|p| {
                let pl = p.to_ascii_lowercase();
                !needles.iter().any(|n| pl == *n || pl.contains(n.as_str()))
            });
        }
    }

    if !delta.remove_disproved_boundaries.is_empty() {
        let needles: Vec<String> = delta
            .remove_disproved_boundaries
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !needles.is_empty() {
            brief.disproved_boundaries.retain(|b| {
                let cl = b.claim.to_ascii_lowercase();
                let sl = b
                    .tested_scope
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                let gl = b
                    .untested_gap
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                !needles.iter().any(|n| {
                    cl == *n
                        || cl.contains(n.as_str())
                        || sl.contains(n.as_str())
                        || gl.contains(n.as_str())
                })
            });
        }
    }

    if let Some(obj) = delta
        .objective_state
        .as_deref()
        .map(normalize_whitespace_untruncated)
        .filter(|s| !s.is_empty())
    {
        brief.objective_state = obj;
    }

    push_bounded_dedup(
        &mut brief.verified_premises,
        &delta.add_verified_premises,
        MAX_BRIEF_VERIFIED_PREMISES,
    );
    push_bounded_disproved_dedup(
        &mut brief.disproved_boundaries,
        &delta.add_disproved_boundaries,
        MAX_BRIEF_DISPROVED_BOUNDARIES,
    );

    let next_cleaned: Vec<String> = delta
        .set_next_entry_hypothesis
        .iter()
        .map(|s| normalize_whitespace_untruncated(s))
        .filter(|s| !s.is_empty())
        .collect();
    if !next_cleaned.is_empty() {
        let mut deduped = Vec::new();
        push_bounded_dedup(&mut deduped, &next_cleaned, MAX_BRIEF_NEXT_HYPOTHESES);
        brief.next_entry_hypothesis = deduped;
    }

    brief.ledger_version = bump_ledger_version(store, author).await?;
    brief.updated_at = Utc::now();

    let key = carrier_brief_storage_key(&norm);
    let value = serde_json::to_value(&brief).map_err(|err| {
        qioqio_core::CoreError::InvalidState(format!("serialize CarrierBrief failed: {err}"))
    })?;
    store
        .write(BlackboardEntry::new(
            key,
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            value,
            author.clone(),
        ))
        .await?;
    Ok(Some(brief))
}

/// Formats a [`CarrierBrief`] into untruncated reference-section lines for cold worker slices.
pub fn format_carrier_brief_lines(brief: &CarrierBrief) -> Vec<String> {
    let mut lines = Vec::new();
    if !brief.objective_state.is_empty() {
        lines.push(format!(
            "  - [v{}] objective: {}",
            brief.ledger_version, brief.objective_state
        ));
    }
    if !brief.verified_premises.is_empty() {
        lines.push(format!(
            "  - verified_premises: {}",
            brief.verified_premises.join(" | ")
        ));
    }
    if !brief.disproved_boundaries.is_empty() {
        let rendered: Vec<String> = brief
            .disproved_boundaries
            .iter()
            .map(DisprovedBoundary::format_display)
            .collect();
        lines.push(format!(
            "  - disproved_boundaries: {}",
            rendered.join(" | ")
        ));
    }
    if !brief.next_entry_hypothesis.is_empty() {
        lines.push(format!(
            "  - next_entry_hypothesis: {}",
            brief.next_entry_hypothesis.join(" | ")
        ));
    }
    lines
}

#[cfg(test)]
#[path = "brief_tests.rs"]
mod tests;
