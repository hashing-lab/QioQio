use std::cmp::Reverse;
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::error::{CoreError, CoreResult};
use crate::types::AgentId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlackboardLayer {
    Core,
    Working,
    Archive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlackboardEntryKind {
    Fact,
    Intent,
    Hint,
    Finding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlackboardOp {
    Write,
    Delete,
    ClaimIntent,
    ReleaseIntent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlackboardEntry {
    pub key: String,
    pub layer: BlackboardLayer,
    pub kind: BlackboardEntryKind,
    pub value: Value,
    pub author: AgentId,
    pub updated_at: DateTime<Utc>,
    pub version: u64,
}

impl BlackboardEntry {
    pub fn new(
        key: impl Into<String>,
        layer: BlackboardLayer,
        kind: BlackboardEntryKind,
        value: Value,
        author: AgentId,
    ) -> Self {
        Self {
            key: key.into(),
            layer,
            kind,
            value,
            author,
            updated_at: Utc::now(),
            version: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentClaim {
    pub key: String,
    pub owner: AgentId,
    pub acquired_at: DateTime<Utc>,
    pub lease_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl IntentClaim {
    pub fn new(
        key: impl Into<String>,
        owner: AgentId,
        lease_secs: u64,
        note: Option<String>,
    ) -> Self {
        Self {
            key: key.into(),
            owner,
            acquired_at: Utc::now(),
            lease_secs,
            note,
        }
    }

    pub fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
        if self.lease_secs == 0 {
            return true;
        }
        let secs = i64::try_from(self.lease_secs).unwrap_or(i64::MAX / 2);
        let delta = TimeDelta::seconds(secs.min(i64::MAX / 2));
        match self.acquired_at.checked_add_signed(delta) {
            Some(expires_at) => now >= expires_at,
            None => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardQuery {
    pub layer: Option<BlackboardLayer>,
    pub kind: Option<BlackboardEntryKind>,
    pub prefix: Option<String>,
    pub top_k: usize,
}

impl Default for BlackboardQuery {
    fn default() -> Self {
        Self {
            layer: None,
            kind: None,
            prefix: None,
            top_k: 32,
        }
    }
}

#[async_trait]
pub trait BlackboardStore: Send + Sync {
    async fn read(&self, key: &str) -> CoreResult<Option<BlackboardEntry>>;
    async fn write(&self, entry: BlackboardEntry) -> CoreResult<u64>;
    async fn delete(&self, key: &str, author: &AgentId) -> CoreResult<bool>;
    async fn list(&self, query: BlackboardQuery) -> CoreResult<Vec<BlackboardEntry>>;
    async fn claim_intent(&self, claim: IntentClaim) -> CoreResult<bool>;
    async fn release_intent(&self, key: &str, owner: &AgentId) -> CoreResult<bool>;
    async fn list_intents(&self) -> CoreResult<Vec<IntentClaim>>;
}

#[derive(Default)]
struct InMemoryBlackboardInner {
    entries: BTreeMap<String, BlackboardEntry>,
    intents: BTreeMap<String, IntentClaim>,
}

#[derive(Default)]
pub struct InMemoryBlackboardStore {
    inner: RwLock<InMemoryBlackboardInner>,
}

impl InMemoryBlackboardStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl BlackboardStore for InMemoryBlackboardStore {
    async fn read(&self, key: &str) -> CoreResult<Option<BlackboardEntry>> {
        let guard = self.inner.read().await;
        Ok(guard.entries.get(key).cloned())
    }

    async fn write(&self, mut entry: BlackboardEntry) -> CoreResult<u64> {
        if entry.key.is_empty() {
            return Err(CoreError::Blackboard(
                "blackboard entry key must not be empty".to_owned(),
            ));
        }
        let mut guard = self.inner.write().await;
        let next_version = guard
            .entries
            .get(&entry.key)
            .map_or(1, |prev| prev.version.saturating_add(1));
        entry.version = next_version;
        guard.entries.insert(entry.key.clone(), entry);
        Ok(next_version)
    }

    async fn delete(&self, key: &str, author: &AgentId) -> CoreResult<bool> {
        let mut guard = self.inner.write().await;
        let removed = guard.entries.remove(key).is_some();
        if removed {
            tracing::debug!(key = %key, author = %author, "deleted blackboard entry");
        }
        Ok(removed)
    }

    async fn list(&self, query: BlackboardQuery) -> CoreResult<Vec<BlackboardEntry>> {
        let guard = self.inner.read().await;
        let mut matches: Vec<BlackboardEntry> = guard
            .entries
            .values()
            .filter(|entry| {
                if let Some(layer) = query.layer
                    && entry.layer != layer
                {
                    return false;
                }
                if let Some(kind) = query.kind
                    && entry.kind != kind
                {
                    return false;
                }
                if let Some(prefix) = &query.prefix
                    && !entry.key.starts_with(prefix)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();

        matches.sort_by(|a, b| {
            a.layer
                .cmp(&b.layer)
                .then_with(|| Reverse(a.updated_at).cmp(&Reverse(b.updated_at)))
                .then_with(|| a.key.cmp(&b.key))
        });
        matches.truncate(query.top_k);
        Ok(matches)
    }

    async fn claim_intent(&self, claim: IntentClaim) -> CoreResult<bool> {
        if claim.key.is_empty() {
            return Err(CoreError::Blackboard(
                "intent claim key must not be empty".to_owned(),
            ));
        }
        let now = Utc::now();
        let mut guard = self.inner.write().await;
        if let Some(existing) = guard.intents.get(&claim.key)
            && !existing.is_expired_at(now)
            && existing.owner != claim.owner
        {
            return Ok(false);
        }
        guard.intents.insert(claim.key.clone(), claim);
        Ok(true)
    }

    async fn release_intent(&self, key: &str, owner: &AgentId) -> CoreResult<bool> {
        let now = Utc::now();
        let mut guard = self.inner.write().await;
        match guard.intents.get(key) {
            Some(existing) if existing.is_expired_at(now) => {
                guard.intents.remove(key);
                Ok(false)
            }
            Some(existing) if existing.owner == *owner => {
                guard.intents.remove(key);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn list_intents(&self) -> CoreResult<Vec<IntentClaim>> {
        let now = Utc::now();
        let mut guard = self.inner.write().await;
        guard.intents.retain(|_, claim| !claim.is_expired_at(now));
        Ok(guard.intents.values().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn write_bumps_version_and_top_k_projection_orders_core_first() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("agent-a");

        let v1 = store
            .write(BlackboardEntry::new(
                "work/1",
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                json!("w1"),
                author.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(v1, 1);

        let v2 = store
            .write(BlackboardEntry::new(
                "work/1",
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                json!("w1-updated"),
                author.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(v2, 2);

        let mut core_old = BlackboardEntry::new(
            "core/1",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("c1"),
            author.clone(),
        );
        core_old.updated_at = Utc::now() - TimeDelta::seconds(60);
        store.write(core_old).await.unwrap();

        let archive_new = BlackboardEntry::new(
            "arch/1",
            BlackboardLayer::Archive,
            BlackboardEntryKind::Hint,
            json!("a1"),
            author.clone(),
        );
        store.write(archive_new).await.unwrap();

        let all = store
            .list(BlackboardQuery {
                top_k: 2,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].key, "core/1");
        assert_eq!(all[1].key, "work/1");

        assert!(store.delete("arch/1", &author).await.unwrap());
        assert!(!store.delete("arch/1", &author).await.unwrap());
    }

    #[tokio::test]
    async fn intent_claim_conflict_idempotent_renewal_and_release() {
        let store = InMemoryBlackboardStore::new();
        let agent_a = AgentId::from_string("agent-a");
        let agent_b = AgentId::from_string("agent-b");

        assert!(
            store
                .claim_intent(IntentClaim::new("file:src/lib.rs", agent_a.clone(), 60, None))
                .await
                .unwrap()
        );
        assert!(
            !store
                .claim_intent(IntentClaim::new("file:src/lib.rs", agent_b.clone(), 60, None))
                .await
                .unwrap()
        );
        // Idempotent renewal by owner
        assert!(
            store
                .claim_intent(IntentClaim::new(
                    "file:src/lib.rs",
                    agent_a.clone(),
                    120,
                    Some("renewed".to_owned()),
                ))
                .await
                .unwrap()
        );
        // Agent B cannot release A's lock
        assert!(!store.release_intent("file:src/lib.rs", &agent_b).await.unwrap());
        // Agent A releases
        assert!(store.release_intent("file:src/lib.rs", &agent_a).await.unwrap());
        // Now Agent B can claim
        assert!(
            store
                .claim_intent(IntentClaim::new("file:src/lib.rs", agent_b.clone(), 60, None))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn intent_claim_expiry_allows_takeover() {
        let store = InMemoryBlackboardStore::new();
        let agent_a = AgentId::from_string("agent-a");
        let agent_b = AgentId::from_string("agent-b");

        let mut expired = IntentClaim::new("task:x", agent_a.clone(), 10, None);
        expired.acquired_at = Utc::now() - TimeDelta::seconds(30);
        assert!(store.claim_intent(expired).await.unwrap());

        assert!(store.list_intents().await.unwrap().is_empty());

        let zero_lease = IntentClaim::new("task:y", agent_a.clone(), 0, None);
        assert!(store.claim_intent(zero_lease).await.unwrap());
        assert!(store.list_intents().await.unwrap().is_empty());

        assert!(
            store
                .claim_intent(IntentClaim::new("task:y", agent_b.clone(), 60, None))
                .await
                .unwrap()
        );
        let active = store.list_intents().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].owner, agent_b);
    }
}
