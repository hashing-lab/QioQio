use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use qioqio_core::{
    CoreError, CoreResult, SandboxHandle, SandboxKind, SnapshotCapable, SnapshotId, SnapshotInfo,
};

use crate::worktree::run_git;

/// No-op [`SnapshotCapable`] implementation for local sandboxes or tests that only need
/// interface compatibility.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSnapshotProvider;

impl NoopSnapshotProvider {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl SnapshotCapable for NoopSnapshotProvider {
    async fn fork_snapshot(
        &self,
        handle: &SandboxHandle,
        label: Option<&str>,
    ) -> CoreResult<SnapshotInfo> {
        Ok(SnapshotInfo {
            id: SnapshotId::new(),
            sandbox_id: handle.id.clone(),
            created_at: Utc::now(),
            label: label.map(str::to_owned),
        })
    }

    async fn restore_snapshot(
        &self,
        _handle: &SandboxHandle,
        _snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        Ok(())
    }

    async fn discard_snapshot(
        &self,
        _handle: &SandboxHandle,
        _snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct WorktreeSnapshotRecord {
    work_dir: PathBuf,
    base_head: String,
    commit_sha: String,
    is_synthetic: bool,
}

/// Git-backed [`SnapshotCapable`] provider storing snapshots under `refs/qioqio-snapshots/<id>`.
///
/// Supports both clean commits and dirty/untracked working-tree states using an isolated
/// temporary `GIT_INDEX_FILE` so the repository's real `.git/index` is never disturbed.
#[derive(Debug, Clone)]
pub struct WorktreeSnapshotProvider {
    ref_namespace: String,
    snapshots: Arc<RwLock<BTreeMap<SnapshotId, WorktreeSnapshotRecord>>>,
}

impl Default for WorktreeSnapshotProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl WorktreeSnapshotProvider {
    pub fn new() -> Self {
        Self {
            ref_namespace: "refs/qioqio-snapshots".to_owned(),
            snapshots: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn with_ref_namespace(mut self, ns: impl Into<String>) -> Self {
        self.ref_namespace = ns.into().trim_end_matches('/').to_owned();
        self
    }

    fn snapshot_ref(&self, id: &SnapshotId) -> String {
        format!("{}/{}", self.ref_namespace, id.as_str())
    }

    fn snapshot_base_ref(&self, id: &SnapshotId) -> String {
        format!("{}-base/{}", self.ref_namespace, id.as_str())
    }
}

async fn run_git_with_env(
    dir: &Path,
    args: &[&str],
    extra_env: &[(&str, &Path)],
) -> CoreResult<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd.output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(CoreError::Sandbox(format!(
            "git {} failed: {stderr}",
            args.join(" ")
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[async_trait]
impl SnapshotCapable for WorktreeSnapshotProvider {
    async fn fork_snapshot(
        &self,
        handle: &SandboxHandle,
        label: Option<&str>,
    ) -> CoreResult<SnapshotInfo> {
        if handle.kind != SandboxKind::GitWorktree && handle.kind != SandboxKind::Local {
            return Err(CoreError::InvalidState(format!(
                "WorktreeSnapshotProvider does not support sandbox kind {:?}",
                handle.kind
            )));
        }

        let (inside_code, _, inside_err) =
            run_git(&handle.work_dir, &["rev-parse", "--is-inside-work-tree"]).await?;
        if inside_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "'{}' is not inside a git worktree: {inside_err}",
                handle.work_dir.display()
            )));
        }

        let (head_code, head_out, head_err) =
            run_git(&handle.work_dir, &["rev-parse", "--verify", "HEAD"]).await?;
        if head_code != 0 {
            return Err(CoreError::InvalidState(format!(
                "cannot snapshot git repository without HEAD commit: {head_err}"
            )));
        }
        let base_head = String::from_utf8_lossy(&head_out).trim().to_owned();

        let (st_code, st_out, st_err) =
            run_git(&handle.work_dir, &["status", "--porcelain"]).await?;
        if st_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "git status failed: {st_err}"
            )));
        }
        let is_dirty = !String::from_utf8_lossy(&st_out).trim().is_empty();

        let snapshot_id = SnapshotId::new();
        let (commit_sha, is_synthetic) = if !is_dirty {
            (base_head.clone(), false)
        } else {
            let git_dir_raw =
                run_git_with_env(&handle.work_dir, &["rev-parse", "--git-dir"], &[]).await?;
            let git_dir = {
                let p = PathBuf::from(git_dir_raw);
                if p.is_absolute() {
                    p
                } else {
                    handle.work_dir.join(p)
                }
            };
            let temp_index_path =
                git_dir.join(format!("qioqio-snapshot-index-{}", snapshot_id.as_str()));
            let real_index = git_dir.join("index");
            if real_index.exists() {
                std::fs::copy(&real_index, &temp_index_path)?;
            }

            let res = async {
                let env = [("GIT_INDEX_FILE", temp_index_path.as_path())];
                run_git_with_env(&handle.work_dir, &["add", "-A"], &env).await?;
                let tree =
                    run_git_with_env(&handle.work_dir, &["write-tree"], &env).await?;
                let clean_label = label.map(|l| l.replace(['\r', '\n'], " "));
                let msg = format!(
                    "qioqio snapshot {}{}",
                    snapshot_id.as_str(),
                    clean_label
                        .as_deref()
                        .map(|l| format!(" ({l})"))
                        .unwrap_or_default()
                );
                run_git_with_env(
                    &handle.work_dir,
                    &[
                        "-c",
                        "user.name=qioqio",
                        "-c",
                        "user.email=qioqio@localhost",
                        "commit-tree",
                        &tree,
                        "-p",
                        &base_head,
                        "-m",
                        &msg,
                    ],
                    &env,
                )
                .await
            }
            .await;

            let _ = std::fs::remove_file(&temp_index_path);
            let sha = res?;
            (sha, true)
        };

        let ref_name = self.snapshot_ref(&snapshot_id);
        let (ref_code, _, ref_err) =
            run_git(&handle.work_dir, &["update-ref", &ref_name, &commit_sha]).await?;
        if ref_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "failed to create snapshot ref '{ref_name}': {ref_err}"
            )));
        }

        if is_synthetic {
            let base_ref_name = self.snapshot_base_ref(&snapshot_id);
            let (base_code, _, base_err) =
                run_git(&handle.work_dir, &["update-ref", &base_ref_name, &base_head]).await?;
            if base_code != 0 {
                let _ = run_git(&handle.work_dir, &["update-ref", "-d", &ref_name]).await;
                return Err(CoreError::Sandbox(format!(
                    "failed to create synthetic snapshot base ref '{base_ref_name}': {base_err}"
                )));
            }
        }

        {
            let mut guard = self.snapshots.write().map_err(|_| {
                CoreError::InvalidState("WorktreeSnapshotProvider map poisoned".to_owned())
            })?;
            guard.insert(
                snapshot_id.clone(),
                WorktreeSnapshotRecord {
                    work_dir: handle.work_dir.clone(),
                    base_head,
                    commit_sha,
                    is_synthetic,
                },
            );
        }

        Ok(SnapshotInfo {
            id: snapshot_id,
            sandbox_id: handle.id.clone(),
            created_at: Utc::now(),
            label: label.map(str::to_owned),
        })
    }

    async fn restore_snapshot(
        &self,
        handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        let record = {
            let guard = self.snapshots.read().map_err(|_| {
                CoreError::InvalidState("WorktreeSnapshotProvider map poisoned".to_owned())
            })?;
            guard.get(snapshot_id).cloned()
        };

        let ref_name = self.snapshot_ref(snapshot_id);
        let (ref_code, ref_out, _) =
            run_git(&handle.work_dir, &["rev-parse", "--verify", &ref_name]).await?;
        if ref_code != 0 {
            return Err(CoreError::NotFound(format!(
                "snapshot '{}' not found (ref '{ref_name}' missing)",
                snapshot_id.as_str()
            )));
        }

        let target_commit = record
            .as_ref()
            .map(|r| r.commit_sha.clone())
            .unwrap_or_else(|| String::from_utf8_lossy(&ref_out).trim().to_owned());
        let work_dir = record
            .as_ref()
            .map(|r| r.work_dir.as_path())
            .unwrap_or(handle.work_dir.as_path());

        let (reset_code, _, reset_err) =
            run_git(work_dir, &["reset", "--hard", &target_commit]).await?;
        if reset_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "git reset --hard failed: {reset_err}"
            )));
        }

        let (clean_code, _, clean_err) = run_git(work_dir, &["clean", "-fd"]).await?;
        if clean_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "git clean -fd failed: {clean_err}"
            )));
        }

        let synthetic_base_head = if let Some(ref rec) = record {
            rec.is_synthetic.then(|| rec.base_head.clone())
        } else {
            let base_ref_name = self.snapshot_base_ref(snapshot_id);
            let (base_code, base_out, _) =
                run_git(work_dir, &["rev-parse", "--verify", &base_ref_name]).await?;
            if base_code == 0 {
                let sha = String::from_utf8_lossy(&base_out).trim().to_owned();
                (!sha.is_empty()).then_some(sha)
            } else {
                None
            }
        };

        if let Some(base_head) = synthetic_base_head {
            let (mixed_code, _, mixed_err) =
                run_git(work_dir, &["reset", "--mixed", &base_head]).await?;
            if mixed_code != 0 {
                return Err(CoreError::Sandbox(format!(
                    "git reset --mixed '{}' failed: {mixed_err}",
                    base_head
                )));
            }
        }

        Ok(())
    }

    async fn discard_snapshot(
        &self,
        handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        let ref_name = self.snapshot_ref(snapshot_id);
        let (verify_code, _, _) =
            run_git(&handle.work_dir, &["rev-parse", "--verify", &ref_name]).await?;
        if verify_code != 0 {
            return Err(CoreError::NotFound(format!(
                "snapshot '{}' not found",
                snapshot_id.as_str()
            )));
        }

        let (del_code, _, del_err) =
            run_git(&handle.work_dir, &["update-ref", "-d", &ref_name]).await?;
        if del_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "failed to delete snapshot ref '{ref_name}': {del_err}"
            )));
        }

        let base_ref_name = self.snapshot_base_ref(snapshot_id);
        let (base_verify_code, _, _) =
            run_git(&handle.work_dir, &["rev-parse", "--verify", &base_ref_name]).await?;
        if base_verify_code == 0 {
            let (base_del_code, _, base_del_err) =
                run_git(&handle.work_dir, &["update-ref", "-d", &base_ref_name]).await?;
            if base_del_code != 0 {
                return Err(CoreError::Sandbox(format!(
                    "failed to delete synthetic snapshot base ref '{base_ref_name}': {base_del_err}"
                )));
            }
        }

        let mut guard = self.snapshots.write().map_err(|_| {
            CoreError::InvalidState("WorktreeSnapshotProvider map poisoned".to_owned())
        })?;
        guard.remove(snapshot_id);
        Ok(())
    }
}

/// Configuration for future Linux kernel OverlayFS copy-on-write snapshot driver.
///
/// Lifecycle when implemented on a privileged host/namespace:
/// 1. `fork_snapshot`: freeze/quiesce upperdir and clone or layer `lowerdir` + `upperdir` + `workdir` -> `merged`.
/// 2. `restore_snapshot`: unmount `merged`, reset `upperdir`/`workdir` to the snapshot's saved `upperdir`, remount.
/// 3. `discard_snapshot`: unmount if temporary and remove snapshot `upperdir`/`workdir` state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayFsSnapshotConfig {
    pub lower_dir: PathBuf,
    pub upper_dir: PathBuf,
    pub work_dir: PathBuf,
    pub merged_dir: PathBuf,
}

impl OverlayFsSnapshotConfig {
    pub fn validate(&self) -> CoreResult<()> {
        for (label, path) in [
            ("lower_dir", &self.lower_dir),
            ("upper_dir", &self.upper_dir),
            ("work_dir", &self.work_dir),
            ("merged_dir", &self.merged_dir),
        ] {
            if !path.is_absolute() {
                return Err(CoreError::InvalidState(format!(
                    "OverlayFS {label} '{}' must be an absolute path",
                    path.display()
                )));
            }
        }
        if self.upper_dir == self.work_dir || self.lower_dir == self.merged_dir {
            return Err(CoreError::InvalidState(
                "OverlayFS directories must be distinct".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Documented stub interface reserved for OverlayFS snapshot integration.
#[derive(Clone, Debug)]
pub struct OverlayFsSnapshotStub {
    config: OverlayFsSnapshotConfig,
}

impl OverlayFsSnapshotStub {
    pub fn new(config: OverlayFsSnapshotConfig) -> CoreResult<Self> {
        config.validate()?;
        Ok(Self { config })
    }

    pub fn config(&self) -> &OverlayFsSnapshotConfig {
        &self.config
    }
}

#[async_trait]
impl SnapshotCapable for OverlayFsSnapshotStub {
    async fn fork_snapshot(
        &self,
        _handle: &SandboxHandle,
        _label: Option<&str>,
    ) -> CoreResult<SnapshotInfo> {
        Err(CoreError::Sandbox(format!(
            "OverlayFS snapshot driver is a reserved stub (lower={}, merged={}); requires kernel overlay mount integration",
            self.config.lower_dir.display(),
            self.config.merged_dir.display()
        )))
    }

    async fn restore_snapshot(
        &self,
        _handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        Err(CoreError::Sandbox(format!(
            "OverlayFS snapshot restore for '{snapshot_id}' is not implemented in stub driver"
        )))
    }

    async fn discard_snapshot(
        &self,
        _handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        Err(CoreError::Sandbox(format!(
            "OverlayFS snapshot discard for '{snapshot_id}' is not implemented in stub driver"
        )))
    }
}

/// Configuration for future Firecracker microVM snapshot driver.
///
/// Lifecycle via Firecracker UNIX control socket API:
/// 1. `fork_snapshot`: `PATCH /vm { state: "Paused" }`, `PUT /snapshot/create { snapshot_path, mem_file_path }`, resume.
/// 2. `restore_snapshot`: spawn fresh Firecracker process and issue `PUT /snapshot/load`.
/// 3. `discard_snapshot`: remove `snapshot_path` and `mem_file_path` artifacts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirecrackerSnapshotConfig {
    pub api_socket_path: PathBuf,
    pub snapshot_dir: PathBuf,
    pub mem_file_name: String,
    pub state_file_name: String,
}

impl FirecrackerSnapshotConfig {
    pub fn validate(&self) -> CoreResult<()> {
        if !self.api_socket_path.is_absolute() {
            return Err(CoreError::InvalidState(format!(
                "Firecracker api_socket_path '{}' must be absolute",
                self.api_socket_path.display()
            )));
        }
        if !self.snapshot_dir.is_absolute() {
            return Err(CoreError::InvalidState(format!(
                "Firecracker snapshot_dir '{}' must be absolute",
                self.snapshot_dir.display()
            )));
        }
        if self.mem_file_name.trim().is_empty() || self.state_file_name.trim().is_empty() {
            return Err(CoreError::InvalidState(
                "Firecracker mem_file_name and state_file_name must be non-empty".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Documented stub interface reserved for Firecracker microVM snapshot integration.
#[derive(Clone, Debug)]
pub struct FirecrackerSnapshotStub {
    config: FirecrackerSnapshotConfig,
}

impl FirecrackerSnapshotStub {
    pub fn new(config: FirecrackerSnapshotConfig) -> CoreResult<Self> {
        config.validate()?;
        Ok(Self { config })
    }

    pub fn config(&self) -> &FirecrackerSnapshotConfig {
        &self.config
    }
}

#[async_trait]
impl SnapshotCapable for FirecrackerSnapshotStub {
    async fn fork_snapshot(
        &self,
        _handle: &SandboxHandle,
        _label: Option<&str>,
    ) -> CoreResult<SnapshotInfo> {
        Err(CoreError::Sandbox(format!(
            "Firecracker snapshot driver is a reserved stub (socket={}, dir={}); requires Firecracker microVM runtime",
            self.config.api_socket_path.display(),
            self.config.snapshot_dir.display()
        )))
    }

    async fn restore_snapshot(
        &self,
        _handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        Err(CoreError::Sandbox(format!(
            "Firecracker snapshot restore for '{snapshot_id}' is not implemented in stub driver"
        )))
    }

    async fn discard_snapshot(
        &self,
        _handle: &SandboxHandle,
        snapshot_id: &SnapshotId,
    ) -> CoreResult<()> {
        Err(CoreError::Sandbox(format!(
            "Firecracker snapshot discard for '{snapshot_id}' is not implemented in stub driver"
        )))
    }
}
