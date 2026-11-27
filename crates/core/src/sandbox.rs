use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::CoreResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxKind {
    Local,
    GitWorktree,
    Docker,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxSpec {
    pub kind: SandboxKind,
    pub workspace_root: PathBuf,
    pub writable_paths: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    pub network_allowed: bool,
    pub docker_image: Option<String>,
    pub env: BTreeMap<String, String>,
    pub env_allowlist: Vec<String>,
    pub read_only_rootfs: bool,
    pub cpu_limit: Option<f32>,
    pub memory_limit_mb: Option<u64>,
}

impl SandboxSpec {
    pub fn local(workspace_root: impl Into<PathBuf>) -> Self {
        let root = workspace_root.into();
        Self {
            kind: SandboxKind::Local,
            writable_paths: vec![root.clone()],
            workspace_root: root,
            denied_paths: Vec::new(),
            network_allowed: false,
            docker_image: None,
            env: BTreeMap::new(),
            env_allowlist: Vec::new(),
            read_only_rootfs: false,
            cpu_limit: None,
            memory_limit_mb: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxHandle {
    pub id: String,
    pub kind: SandboxKind,
    pub workspace_root: PathBuf,
    pub work_dir: PathBuf,
    pub branch: Option<String>,
    pub container_id: Option<String>,
    pub writable_paths: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    pub network_allowed: bool,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub stdin: Option<String>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
}

impl ExecRequest {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            cwd: None,
            env: BTreeMap::new(),
            stdin: None,
            timeout_ms: None,
            max_output_bytes: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictReport {
    pub source_branch: String,
    pub target_branch: String,
    pub conflicting_files: Vec<PathBuf>,
    pub has_conflicts: bool,
    pub details: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub merged: bool,
    pub source_branch: String,
    pub target_branch: String,
    pub merge_commit: Option<String>,
    pub conflict_report: Option<ConflictReport>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SnapshotId(pub String);

impl SnapshotId {
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for SnapshotId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for SnapshotId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub id: SnapshotId,
    pub sandbox_id: String,
    pub created_at: DateTime<Utc>,
    pub label: Option<String>,
}

#[async_trait]
pub trait SandboxProvider: Send + Sync {
    fn kind(&self) -> SandboxKind;
    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle>;
    async fn exec(&self, handle: &SandboxHandle, req: ExecRequest) -> CoreResult<ExecOutput>;
    async fn teardown(&self, handle: &SandboxHandle) -> CoreResult<()>;
}

#[async_trait]
pub trait WorktreeMergeQueue: Send + Sync {
    async fn enqueue_rebase_merge(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<MergeOutcome>;

    async fn detect_conflicts(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<ConflictReport>;
}

#[async_trait]
pub trait SnapshotCapable: Send + Sync {
    async fn fork_snapshot(
        &self,
        handle: &SandboxHandle,
        label: Option<&str>,
    ) -> CoreResult<SnapshotInfo>;

    async fn restore_snapshot(
        &self,
        handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()>;

    async fn discard_snapshot(
        &self,
        handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_spec_merge_conflict_snapshot_roundtrip() {
        let mut spec = SandboxSpec::local("/tmp/ws");
        spec.denied_paths.push(PathBuf::from("/tmp/ws/.env"));
        spec.env_allowlist.push("PATH".to_owned());
        spec.cpu_limit = Some(2.0);
        spec.memory_limit_mb = Some(1024);

        let spec_json = serde_json::to_string(&spec).unwrap();
        let spec_round: SandboxSpec = serde_json::from_str(&spec_json).unwrap();
        assert_eq!(spec_round, spec);

        let conflict = ConflictReport {
            source_branch: "agent/1".to_owned(),
            target_branch: "main".to_owned(),
            conflicting_files: vec![PathBuf::from("src/lib.rs")],
            has_conflicts: true,
            details: Some("both modified".to_owned()),
        };
        let conflict_round: ConflictReport =
            serde_json::from_str(&serde_json::to_string(&conflict).unwrap()).unwrap();
        assert_eq!(conflict_round, conflict);

        let merge = MergeOutcome {
            merged: false,
            source_branch: "agent/1".to_owned(),
            target_branch: "main".to_owned(),
            merge_commit: None,
            conflict_report: Some(conflict),
            message: "conflict detected".to_owned(),
        };
        let merge_round: MergeOutcome =
            serde_json::from_str(&serde_json::to_string(&merge).unwrap()).unwrap();
        assert_eq!(merge_round, merge);

        let snap = SnapshotInfo {
            id: SnapshotId::new(),
            sandbox_id: "sb-1".to_owned(),
            created_at: Utc::now(),
            label: Some("pre-edit".to_owned()),
        };
        let snap_round: SnapshotInfo =
            serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
        assert_eq!(snap_round, snap);
    }
}
