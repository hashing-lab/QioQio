//! Reserved remote synchronization abstraction for future OpenFact Cloud / Git / HTTP sharing.
//!
//! v1 ships purely local (`NoopRemoteSync`); Phase 3 adapters implement [`RemoteSync`] without
//! altering the SQLite schema or deterministic OpenFact Pack wire format.

use std::path::Path;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::{FactError, FactResult};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteTarget {
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushReceipt {
    pub remote: String,
    pub bundle_id: String,
    pub uploaded_bytes: u64,
    pub remote_ref: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullReceipt {
    pub remote: String,
    pub bundle_id: String,
    pub downloaded_path: String,
    pub records_fetched: usize,
}

#[async_trait]
pub trait RemoteSync: Send + Sync {
    async fn push_pack(&self, pack_path: &Path, target: &RemoteTarget) -> FactResult<PushReceipt>;

    async fn pull_pack(
        &self,
        target: &RemoteTarget,
        since: Option<&str>,
        out_dir: &Path,
    ) -> FactResult<PullReceipt>;
}

/// Offline v1 placeholder returning an explicit `Storage` error if remote sync is invoked.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopRemoteSync;

#[async_trait]
impl RemoteSync for NoopRemoteSync {
    async fn push_pack(&self, _pack_path: &Path, target: &RemoteTarget) -> FactResult<PushReceipt> {
        Err(FactError::Storage(format!(
            "remote push to '{}' is not configured in local-only v1; export an OpenFact Pack directory or .ofpack.tar.gz to share",
            target.endpoint
        )))
    }

    async fn pull_pack(
        &self,
        target: &RemoteTarget,
        _since: Option<&str>,
        _out_dir: &Path,
    ) -> FactResult<PullReceipt> {
        Err(FactError::Storage(format!(
            "remote pull from '{}' is not configured in local-only v1; use `fact import <pack>` for local/Git bundles",
            target.endpoint
        )))
    }
}
