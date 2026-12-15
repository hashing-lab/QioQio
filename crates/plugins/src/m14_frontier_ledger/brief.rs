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
use super::policy::fnv1a_64;

pub const CARRIER_BRIEF_KEY_PREFIX: &str = "frontier/brief/";
pub const MAX_CARRIER_BRIEF_CHARS: usize = 2_500;
pub const MAX_BRIEF_OBJECTIVE_CHARS: usize = 280;
pub const MAX_BRIEF_ITEM_CHARS: usize = 200;
pub const MAX_BRIEF_VERIFIED_PREMISES: usize = 5;
pub const MAX_BRIEF_DISPROVED_BOUNDARIES: usize = 5;
pub const MAX_BRIEF_NEXT_HYPOTHESES: usize = 2;

/// Bounded 4-section structured narrative brief pinned per cohesive carrier/host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierBrief {
    pub carrier_key: String,
    #[serde(default)]
    pub objective_state: String,
    #[serde(default)]
    pub verified_premises: Vec<String>,
    #[serde(default)]
    pub disproved_boundaries: Vec<String>,
    #[serde(default)]
    pub next_entry_hypothesis: Vec<String>,
    #[serde(default)]
    pub ledger_version: u64,
    pub updated_at: DateTime<Utc>,
}

/// Incremental update delta emitted by a worker's `ProbeVerdict` or a `DeepReplan` Synthesizer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierBriefDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_state: Option<String>,
    #[serde(default, alias = "verified_premises")]
    pub add_verified_premises: Vec<String>,
    #[serde(default, alias = "disproved_boundaries")]
    pub add_disproved_boundaries: Vec<String>,
    #[serde(default, alias = "next_entry_hypothesis")]
    pub set_next_entry_hypothesis: Vec<String>,
    #[serde(default)]
    pub remove_premises: Vec<String>,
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
                .all(|s| s.trim().is_empty())
            && self
                .set_next_entry_hypothesis
                .iter()
                .all(|s| s.trim().is_empty())
            && self.remove_premises.iter().all(|s| s.trim().is_empty())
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

fn compact_clip(raw: &str, max_chars: usize) -> String {
    let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = single.chars().take(max_chars).collect();
    if single.chars().count() > max_chars && max_chars > 3 {
        out.truncate(out.char_indices().rev().nth(2).map_or(0, |(i, _)| i));
        out.push_str("...");
    }
    out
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
        let cleaned = compact_clip(raw, MAX_BRIEF_ITEM_CHARS);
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

fn enforce_brief_size_cap(brief: &mut CarrierBrief) {
    while format_carrier_brief_lines(brief).join("\n").len() > MAX_CARRIER_BRIEF_CHARS {
        if brief.disproved_boundaries.len() > 1 {
            brief.disproved_boundaries.remove(0);
        } else if brief.verified_premises.len() > 1 {
            brief.verified_premises.remove(0);
        } else if brief.next_entry_hypothesis.len() > 1 {
            brief.next_entry_hypothesis.remove(0);
        } else if brief.objective_state.chars().count() > 120 {
            brief.objective_state = compact_clip(&brief.objective_state, 120);
        } else {
            break;
        }
    }
}

/// Applies `delta` incrementally onto the [`CarrierBrief`] for `carrier_key`, enforces hard
/// section & byte bounds, bumps `ledger_version`, and persists the updated brief.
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

    if let Some(obj) = delta
        .objective_state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        brief.objective_state = compact_clip(obj, MAX_BRIEF_OBJECTIVE_CHARS);
    }

    push_bounded_dedup(
        &mut brief.verified_premises,
        &delta.add_verified_premises,
        MAX_BRIEF_VERIFIED_PREMISES,
    );
    push_bounded_dedup(
        &mut brief.disproved_boundaries,
        &delta.add_disproved_boundaries,
        MAX_BRIEF_DISPROVED_BOUNDARIES,
    );

    let next_cleaned: Vec<String> = delta
        .set_next_entry_hypothesis
        .iter()
        .map(|s| compact_clip(s, MAX_BRIEF_ITEM_CHARS))
        .filter(|s| !s.is_empty())
        .collect();
    if !next_cleaned.is_empty() {
        let mut deduped = Vec::new();
        push_bounded_dedup(&mut deduped, &next_cleaned, MAX_BRIEF_NEXT_HYPOTHESES);
        brief.next_entry_hypothesis = deduped;
    }

    enforce_brief_size_cap(&mut brief);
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

/// Formats a [`CarrierBrief`] into compact reference-section lines for cold worker slices.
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
        lines.push(format!(
            "  - disproved_boundaries: {}",
            brief.disproved_boundaries.join(" | ")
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
