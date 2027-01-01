//! Git-backed [`RemoteSync`] adapter (`GitRemoteSync`): shares deterministic `PackFormat::Dir`
//! bundles via any standard Git repository (GitHub, GitLab, Gitea, or local bare repo) with
//! PR-friendly line-oriented JSONL diffs and zero proprietary cloud server required.

use std::path::{Path, PathBuf};
use std::process::Command;

use async_trait::async_trait;

use crate::error::{FactError, FactResult};
use crate::pack::export::FILE_MANIFEST;
use crate::pack::PackManifest;
use crate::sync::{PullReceipt, PushReceipt, RemoteSync, RemoteTarget};

/// Configuration for [`GitRemoteSync`].
#[derive(Clone, Debug)]
pub struct GitRemoteSync {
    /// When false, commits deterministically into the local repo checkout without running `git push`.
    pub push_to_remote: bool,
    /// Optional git remote name (defaults to `"origin"`).
    pub remote_name: String,
    /// Optional git branch name (when `None`, uses current HEAD branch).
    pub branch: Option<String>,
}

impl Default for GitRemoteSync {
    fn default() -> Self {
        Self {
            push_to_remote: true,
            remote_name: "origin".to_owned(),
            branch: None,
        }
    }
}

impl GitRemoteSync {
    pub fn local_commit_only() -> Self {
        Self {
            push_to_remote: false,
            ..Default::default()
        }
    }
}

fn sanitize_namespace(ns: Option<&str>) -> FactResult<PathBuf> {
    let raw = ns.unwrap_or("default").trim();
    if raw.is_empty() {
        return Ok(PathBuf::from("default"));
    }
    let mut out = PathBuf::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') {
            return Err(FactError::Validation(format!(
                "invalid remote sync namespace '{raw}'"
            )));
        }
        out.push(seg);
    }
    Ok(out)
}

struct ScratchCheckoutGuard {
    path: PathBuf,
    cleanup: bool,
}

impl Drop for ScratchCheckoutGuard {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn run_git(repo_dir: &Path, args: &[&str]) -> FactResult<String> {
    let out = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .output()
        .map_err(|e| FactError::Storage(format!("failed to invoke git {:?}: {e}", args)))?;
    if !out.status.success() {
        return Err(FactError::Storage(format!(
            "git {:?} failed (exit {:?}): {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn ensure_checkout(endpoint: &str, scratch_parent: &Path) -> FactResult<(PathBuf, bool)> {
    let ep_path = Path::new(endpoint);
    if ep_path.is_dir() && ep_path.join(".git").exists() {
        return Ok((ep_path.to_path_buf(), false));
    }
    // Clone bare local repo or remote URL into scratch_parent/repo
    let clone_dir = scratch_parent.join("git_sync_checkout");
    if clone_dir.exists() {
        let _ = std::fs::remove_dir_all(&clone_dir);
    }
    std::fs::create_dir_all(scratch_parent)?;
    let out = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["clone", "--depth", "1", "--", endpoint])
        .arg(&clone_dir)
        .output()
        .map_err(|e| FactError::Storage(format!("failed to invoke git clone: {e}")))?;
    if !out.status.success() {
        return Err(FactError::Storage(format!(
            "git clone '{}' failed: {}",
            endpoint,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok((clone_dir, true))
}

#[async_trait]
impl RemoteSync for GitRemoteSync {
    async fn push_pack(&self, pack_path: &Path, target: &RemoteTarget) -> FactResult<PushReceipt> {
        if !pack_path.is_dir() {
            return Err(FactError::Validation(format!(
                "GitRemoteSync expects a PackFormat::Dir directory, got '{}'",
                pack_path.display()
            )));
        }
        let manifest_bytes = std::fs::read(pack_path.join(FILE_MANIFEST))?;
        let manifest: PackManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| FactError::PackIntegrity(format!("invalid manifest.json: {e}")))?;

        let tmp_root = std::env::temp_dir().join(format!(
            "qioqio_fact_git_push_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let (repo_dir, is_temp_clone) = ensure_checkout(&target.endpoint, &tmp_root)?;
        let _checkout_guard = ScratchCheckoutGuard {
            path: tmp_root,
            cleanup: is_temp_clone,
        };
        let ns_rel = sanitize_namespace(target.namespace.as_deref())?;
        let dest_dir = repo_dir.join("packs").join(&ns_rel);
        std::fs::create_dir_all(&dest_dir)?;

        let mut uploaded_bytes = 0u64;
        for entry in std::fs::read_dir(pack_path)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let dst = dest_dir.join(entry.file_name());
                let bytes = std::fs::read(entry.path())?;
                uploaded_bytes += bytes.len() as u64;
                std::fs::write(&dst, &bytes)?;
            }
        }

        let rel_stage = Path::new("packs").join(&ns_rel);
        let rel_stage_str = rel_stage.to_string_lossy().into_owned();
        run_git(&repo_dir, &["add", "--", &rel_stage_str])?;

        // Check if anything actually changed before committing.
        let status = run_git(&repo_dir, &["status", "--porcelain", "--", &rel_stage_str])?;
        let commit_sha = if status.is_empty() {
            run_git(&repo_dir, &["rev-parse", "HEAD"])?
        } else {
            let msg = format!(
                "openfact({}): sync {} ({} facts)",
                target.namespace.as_deref().unwrap_or("default"),
                manifest.bundle_id,
                manifest.record_counts.facts
            );
            run_git(
                &repo_dir,
                &[
                    "-c",
                    "user.name=qioqio-openfact",
                    "-c",
                    "user.email=openfact@local",
                    "commit",
                    "-m",
                    &msg,
                ],
            )?;
            run_git(&repo_dir, &["rev-parse", "HEAD"])?
        };

        if self.push_to_remote {
            let mut push_args = vec!["push", self.remote_name.as_str()];
            if let Some(br) = self.branch.as_deref().filter(|s| !s.trim().is_empty()) {
                push_args.push(br);
            } else {
                push_args.push("HEAD");
            }
            run_git(&repo_dir, &push_args)?;
        }

        Ok(PushReceipt {
            remote: target.name.clone(),
            bundle_id: manifest.bundle_id,
            uploaded_bytes,
            remote_ref: format!("git:{commit_sha}:packs/{}", ns_rel.display()),
        })
    }

    async fn pull_pack(
        &self,
        target: &RemoteTarget,
        _since: Option<&str>,
        out_dir: &Path,
    ) -> FactResult<PullReceipt> {
        let tmp_root = std::env::temp_dir().join(format!(
            "qioqio_fact_git_pull_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let (repo_dir, is_temp_clone) = ensure_checkout(&target.endpoint, &tmp_root)?;
        let _checkout_guard = ScratchCheckoutGuard {
            path: tmp_root,
            cleanup: is_temp_clone,
        };
        if !is_temp_clone && self.push_to_remote {
            // Pull latest if working with an existing non-bare checkout that has a remote.
            let _ = run_git(&repo_dir, &["pull", "--ff-only"]);
        }

        let ns_rel = sanitize_namespace(target.namespace.as_deref())?;
        let src_dir = repo_dir.join("packs").join(&ns_rel);
        if !src_dir.join(FILE_MANIFEST).is_file() {
            return Err(FactError::NotFound(format!(
                "no OpenFact Pack found at '{}'",
                src_dir.display()
            )));
        }

        std::fs::create_dir_all(out_dir)?;
        for entry in std::fs::read_dir(&src_dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                std::fs::copy(entry.path(), out_dir.join(entry.file_name()))?;
            }
        }
        let manifest_bytes = std::fs::read(out_dir.join(FILE_MANIFEST))?;
        let manifest: PackManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| FactError::PackIntegrity(format!("invalid pulled manifest.json: {e}")))?;

        Ok(PullReceipt {
            remote: target.name.clone(),
            bundle_id: manifest.bundle_id,
            downloaded_path: out_dir.display().to_string(),
            records_fetched: manifest.record_counts.facts,
        })
    }
}
