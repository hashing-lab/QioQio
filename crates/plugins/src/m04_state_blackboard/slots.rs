//! Structured keyed semantic slots with explicit `supersede_key` archival for `M04`.
//!
//! Replaces unbounded free-text graffiti walls with 5 typed collaborative slots:
//! - [`BlackboardSlotKind::Constraints`]
//! - [`BlackboardSlotKind::InterfaceContracts`]
//! - [`BlackboardSlotKind::AcceptedDecisions`]
//! - [`BlackboardSlotKind::OpenConflicts`]
//! - [`BlackboardSlotKind::Artifacts`]

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state_bridge::{MAX_DIGEST_ANCHOR_CHARS, clip_digest_anchor};

pub const SLOT_KEY_PREFIX: &str = "slot/";
const SLOT_QUERY_TOP_K: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlackboardSlotKind {
    Constraints,
    InterfaceContracts,
    AcceptedDecisions,
    OpenConflicts,
    Artifacts,
}

impl BlackboardSlotKind {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "constraints" | "constraint" => Ok(Self::Constraints),
            "interface_contracts" | "interface_contract" | "contracts" | "contract" => {
                Ok(Self::InterfaceContracts)
            }
            "accepted_decisions" | "accepted_decision" | "decisions" | "decision" => {
                Ok(Self::AcceptedDecisions)
            }
            "open_conflicts" | "open_conflict" | "conflicts" | "conflict" => {
                Ok(Self::OpenConflicts)
            }
            "artifacts" | "artifact" => Ok(Self::Artifacts),
            other => Err(CoreError::Blackboard(format!(
                "unknown semantic slot '{other}' (expected constraints, interface_contracts, accepted_decisions, open_conflicts, or artifacts)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Constraints => "constraints",
            Self::InterfaceContracts => "interface_contracts",
            Self::AcceptedDecisions => "accepted_decisions",
            Self::OpenConflicts => "open_conflicts",
            Self::Artifacts => "artifacts",
        }
    }

    pub fn default_layer(self) -> BlackboardLayer {
        match self {
            Self::Constraints | Self::InterfaceContracts | Self::AcceptedDecisions => {
                BlackboardLayer::Core
            }
            Self::OpenConflicts | Self::Artifacts => BlackboardLayer::Working,
        }
    }

    pub fn default_entry_kind(self) -> BlackboardEntryKind {
        match self {
            Self::Constraints | Self::InterfaceContracts | Self::AcceptedDecisions => {
                BlackboardEntryKind::Fact
            }
            Self::OpenConflicts | Self::Artifacts => BlackboardEntryKind::Finding,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotStatus {
    #[default]
    Active,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlotEntryRecord {
    pub slot: BlackboardSlotKind,
    pub key: String,
    pub storage_key: String,
    pub value: Value,
    #[serde(default)]
    pub status: SlotStatus,
    #[serde(default)]
    pub critical: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    pub author: AgentId,
    pub updated_at: DateTime<Utc>,
}

/// Builds the canonical keyed storage path `slot/<kind>/<key>`.
pub fn slot_storage_key(slot: BlackboardSlotKind, key: &str) -> String {
    let trimmed = key.trim();
    let expected_prefix = format!("{SLOT_KEY_PREFIX}{}/", slot.as_str());
    if trimmed.starts_with(&expected_prefix) {
        trimmed.to_owned()
    } else if trimmed.starts_with(SLOT_KEY_PREFIX) {
        trimmed.to_owned()
    } else {
        format!("{expected_prefix}{trimmed}")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SlotWriteRequest {
    pub slot: BlackboardSlotKind,
    pub key: String,
    pub value: Value,
    pub supersede_key: Option<String>,
    pub critical: bool,
    pub author: AgentId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SlotWriteOutcome {
    pub record: SlotEntryRecord,
    pub version: u64,
    pub archived_superseded_key: Option<String>,
}

/// Archives a prior slot/blackboard entry when explicitly superseded by `replacement_key`.
pub async fn archive_superseded_entry(
    store: &dyn BlackboardStore,
    old_key: &str,
    slot_hint: Option<BlackboardSlotKind>,
    replacement_key: &str,
    author: &AgentId,
) -> CoreResult<Option<String>> {
    let trimmed = old_key.trim();
    if trimmed.is_empty() || trimmed == replacement_key {
        return Ok(None);
    }

    let candidate_key = if store.read(trimmed).await?.is_some() {
        trimmed.to_owned()
    } else if let Some(slot) = slot_hint {
        let prefixed = slot_storage_key(slot, trimmed);
        if prefixed != replacement_key && store.read(&prefixed).await?.is_some() {
            prefixed
        } else {
            return Ok(None);
        }
    } else {
        return Ok(None);
    };

    let Some(existing) = store.read(&candidate_key).await? else {
        return Ok(None);
    };
    let archived_val = if let Ok(mut slot_rec) =
        serde_json::from_value::<SlotEntryRecord>(existing.value.clone())
    {
        slot_rec.status = SlotStatus::Superseded;
        slot_rec.superseded_by = Some(replacement_key.to_owned());
        slot_rec.updated_at = Utc::now();
        serde_json::to_value(&slot_rec)?
    } else {
        match existing.value {
            Value::Object(mut map) => {
                map.insert("status".to_owned(), json!("superseded"));
                map.insert("superseded_by".to_owned(), json!(replacement_key));
                Value::Object(map)
            }
            other => json!({
                "previous_value": other,
                "status": "superseded",
                "superseded_by": replacement_key,
            }),
        }
    };

    let archived = BlackboardEntry::new(
        candidate_key.clone(),
        BlackboardLayer::Archive,
        existing.kind,
        archived_val,
        author.clone(),
    );
    store.write(archived).await?;
    Ok(Some(candidate_key))
}

/// Writes or overwrites a keyed collaborative slot entry, archiving `supersede_key` if given.
pub async fn write_slot_entry(
    store: &dyn BlackboardStore,
    req: SlotWriteRequest,
) -> CoreResult<SlotWriteOutcome> {
    let key_norm = req.key.trim();
    if key_norm.is_empty() {
        return Err(CoreError::Blackboard(
            "semantic slot key must not be empty".to_owned(),
        ));
    }
    let storage_key = slot_storage_key(req.slot, key_norm);
    let archived_superseded_key = if let Some(old) = req.supersede_key.as_deref() {
        archive_superseded_entry(store, old, Some(req.slot), &storage_key, &req.author).await?
    } else {
        None
    };

    let record = SlotEntryRecord {
        slot: req.slot,
        key: key_norm.to_owned(),
        storage_key: storage_key.clone(),
        value: req.value,
        status: SlotStatus::Active,
        critical: req.critical,
        superseded_by: None,
        author: req.author.clone(),
        updated_at: Utc::now(),
    };
    let entry = BlackboardEntry::new(
        storage_key,
        req.slot.default_layer(),
        req.slot.default_entry_kind(),
        serde_json::to_value(&record)?,
        req.author,
    );
    let version = store.write(entry).await?;
    Ok(SlotWriteOutcome {
        record,
        version,
        archived_superseded_key,
    })
}

/// Lists all active (non-superseded, non-archived) semantic slot records.
pub async fn list_active_slots(store: &dyn BlackboardStore) -> CoreResult<Vec<SlotEntryRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(SLOT_KEY_PREFIX.to_owned()),
            top_k: SLOT_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if entry.layer == BlackboardLayer::Archive {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<SlotEntryRecord>(entry.value)
            && rec.status == SlotStatus::Active
        {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| a.slot.cmp(&b.slot).then_with(|| a.key.cmp(&b.key)));
    Ok(out)
}

/// Returns active critical `OpenConflicts` entries that should block stop when enabled.
pub async fn list_critical_open_conflicts(
    store: &dyn BlackboardStore,
) -> CoreResult<Vec<SlotEntryRecord>> {
    let slots = list_active_slots(store).await?;
    Ok(slots
        .into_iter()
        .filter(|rec| rec.slot == BlackboardSlotKind::OpenConflicts && rec.critical)
        .collect())
}

/// Returns `true` if a generic blackboard entry has been superseded or marked stale/archived.
pub fn is_entry_inactive(entry: &BlackboardEntry) -> bool {
    entry.layer == BlackboardLayer::Archive
        || entry
            .value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| {
                s.eq_ignore_ascii_case("stale") || s.eq_ignore_ascii_case("superseded")
            })
}

/// Renders a compact (`<= 300` tokens) `M04` semantic digest anchor for `M05::pre_compact`.
pub async fn render_m04_digest_anchor(store: &dyn BlackboardStore) -> CoreResult<Option<String>> {
    let slots = list_active_slots(store).await?;
    let core = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            kind: None,
            prefix: None,
            top_k: 12,
        })
        .await?;

    let non_slot_core: Vec<&BlackboardEntry> = core
        .iter()
        .filter(|e| !e.key.starts_with(SLOT_KEY_PREFIX) && !is_entry_inactive(e))
        .take(6)
        .collect();

    if slots.is_empty() && non_slot_core.is_empty() {
        return Ok(None);
    }

    let mut lines = vec!["[M04 Active Contracts & Decisions]".to_owned()];
    for rec in slots.iter().take(12) {
        let crit = if rec.critical { " [CRITICAL]" } else { "" };
        let val_str = match &rec.value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        lines.push(format!(
            "- [{}]{} {}: {}",
            rec.slot.as_str(),
            crit,
            rec.key,
            clip_digest_anchor(&val_str, 110)
        ));
    }
    for entry in non_slot_core {
        let val_str = match &entry.value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        lines.push(format!(
            "- {}: {}",
            entry.key,
            clip_digest_anchor(&val_str, 110)
        ));
    }

    Ok(Some(clip_digest_anchor(
        &lines.join("\n"),
        MAX_DIGEST_ANCHOR_CHARS,
    )))
}
