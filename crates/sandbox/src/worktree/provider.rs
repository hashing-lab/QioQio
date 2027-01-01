use super::*;

use super::git::{
    detect_conflicts_unlocked, ensure_exclude_entry, git_rev_parse_stdout, has_git_identity,
    parse_nul_paths, run_git, run_git_ok,
};
use super::remap::{
    RemappedWritablePath, remap_denied_paths_for_worktree, remap_writable_paths_for_worktree,
};

#[derive(Clone, Debug)]
struct ProvisionedWorktreeState {
    env: BTreeMap<String, String>,
    env_allowlist: Vec<String>,
    read_only_rootfs: bool,
    tmp_dir: Arc<ScopedSandboxTempDir>,
    proxy: Option<Arc<ScopedNetProxy>>,
}

/// Git-worktree-backed sandbox provider with a serialized FIFO rebase/merge queue.
#[derive(Debug, Clone)]
pub struct GitWorktreeProvider {
    worktree_base_dir: Option<PathBuf>,
    delete_branch_on_teardown: bool,
    baseline_allowlist: Vec<String>,
    default_timeout_ms: Option<u64>,
    default_max_output_bytes: Option<usize>,
    sandbox_config: LocalSandboxConfig,
    merge_locks: Arc<std::sync::Mutex<BTreeMap<PathBuf, Arc<AsyncMutex<()>>>>>,
    provisioned: Arc<RwLock<BTreeMap<String, ProvisionedWorktreeState>>>,
}

impl Default for GitWorktreeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl GitWorktreeProvider {
    pub fn new() -> Self {
        Self {
            worktree_base_dir: None,
            delete_branch_on_teardown: true,
            baseline_allowlist: vec!["PATH".to_owned()],
            default_timeout_ms: None,
            default_max_output_bytes: None,
            sandbox_config: LocalSandboxConfig::default(),
            merge_locks: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            provisioned: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn with_worktree_base_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.worktree_base_dir = Some(dir.into());
        self
    }

    pub fn with_delete_branch_on_teardown(mut self, delete: bool) -> Self {
        self.delete_branch_on_teardown = delete;
        self
    }

    pub fn with_baseline_allowlist(mut self, allowlist: Vec<String>) -> Self {
        self.baseline_allowlist = allowlist;
        self
    }

    pub fn with_sandbox_config(mut self, cfg: LocalSandboxConfig) -> Self {
        self.sandbox_config = cfg;
        self
    }

    pub fn with_fail_closed(mut self, fail_closed: bool) -> Self {
        self.sandbox_config.fail_closed = fail_closed;
        self
    }

    pub fn with_network_mode(mut self, network_mode: OsNetworkMode) -> Self {
        self.sandbox_config.network_mode = network_mode;
        self
    }

    pub fn proxy_for_handle(&self, handle_id: &str) -> Option<Arc<ScopedNetProxy>> {
        self.provisioned
            .read()
            .ok()
            .and_then(|guard| guard.get(handle_id).and_then(|st| st.proxy.clone()))
    }

    fn repo_merge_lock(&self, repo_root: &Path) -> CoreResult<Arc<AsyncMutex<()>>> {
        let key = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
        let mut guard = self.merge_locks.lock().map_err(|_| {
            CoreError::InvalidState("GitWorktreeProvider merge lock map poisoned".to_owned())
        })?;
        let lock = guard
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())));
        Ok(Arc::clone(lock))
    }
}

#[async_trait]
impl SandboxProvider for GitWorktreeProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::GitWorktree
    }

    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        if spec.kind != SandboxKind::GitWorktree {
            return Err(CoreError::InvalidState(format!(
                "GitWorktreeProvider cannot provision sandbox kind {:?}",
                spec.kind
            )));
        }
        ensure_os_sandbox_supported(&self.sandbox_config)?;
        if !spec.workspace_root.exists() {
            return Err(CoreError::NotFound(format!(
                "workspace_root '{}' does not exist",
                spec.workspace_root.display()
            )));
        }

        let (top_code, top_out, top_err) =
            run_git(&spec.workspace_root, &["rev-parse", "--show-toplevel"]).await?;
        if top_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "'{}' is not a git repository: {top_err}",
                spec.workspace_root.display()
            )));
        }
        let repo_root_raw = PathBuf::from(String::from_utf8_lossy(&top_out).trim());
        let repo_root = std::fs::canonicalize(&repo_root_raw)?;

        let (head_code, _, head_err) =
            run_git(&repo_root, &["rev-parse", "--verify", "HEAD"]).await?;
        if head_code != 0 {
            return Err(CoreError::InvalidState(format!(
                "git repository '{}' has no commits (HEAD does not resolve): {head_err}",
                repo_root.display()
            )));
        }

        let worktree_base = match &self.worktree_base_dir {
            Some(dir) if dir.is_relative() => repo_root.join(dir),
            Some(dir) => dir.clone(),
            None => resolve_default_worktree_base(&repo_root),
        };
        std::fs::create_dir_all(&worktree_base)?;
        let canon_worktree_base = std::fs::canonicalize(&worktree_base)?;

        if let Ok(rel) = canon_worktree_base.strip_prefix(&repo_root)
            && !rel.as_os_str().is_empty()
        {
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let exclude_entry = format!("{rel_posix}/");
            let common_raw =
                git_rev_parse_stdout(&repo_root, &["rev-parse", "--git-common-dir"]).await?;
            let common_dir = {
                let p = PathBuf::from(common_raw);
                if p.is_absolute() { p } else { repo_root.join(p) }
            };
            ensure_exclude_entry(&common_dir, &exclude_entry)?;
        }

        let remapped_writable = if spec.writable_paths.is_empty() {
            None
        } else {
            Some(remap_writable_paths_for_worktree(
                &spec.workspace_root,
                &repo_root,
                &spec.writable_paths,
            )?)
        };

        let id = Uuid::new_v4().simple().to_string();
        let branch = format!("qioqio/{id}");
        let work_dir_raw = canon_worktree_base.join(&id);
        let work_dir_str = work_dir_raw.to_string_lossy().into_owned();

        // Prepare temp dir and validate/start any scoped network proxy BEFORE creating the git
        // worktree & branch so failed policy validation never leaks an orphaned worktree on disk.
        let tmp_dir = Arc::new(ScopedSandboxTempDir::create()?);
        let proxy = maybe_start_scoped_proxy(spec.network_allowed, &self.sandbox_config)
            .await?
            .map(Arc::new);

        run_git_ok(
            &repo_root,
            &["worktree", "add", "-b", &branch, &work_dir_str, "HEAD"],
        )
        .await?;

        let work_dir = std::fs::canonicalize(&work_dir_raw)?;
        let state = ProvisionedWorktreeState {
            env: spec.env.clone(),
            env_allowlist: spec.env_allowlist.clone(),
            read_only_rootfs: spec.read_only_rootfs,
            tmp_dir,
            proxy,
        };
        {
            let mut guard = self.provisioned.write().map_err(|_| {
                CoreError::InvalidState("GitWorktreeProvider state lock poisoned".to_owned())
            })?;
            guard.insert(id.clone(), state);
        }

        let mut metadata = BTreeMap::new();
        metadata.insert(META_ENV_ALLOWLIST_KEY.to_owned(), json!(spec.env_allowlist));
        metadata.insert(
            "qioqio.read_only_rootfs".to_owned(),
            json!(spec.read_only_rootfs),
        );

        let writable_paths = match remapped_writable {
            Some(items) => items
                .into_iter()
                .map(|item| match item {
                    RemappedWritablePath::WorktreeRel(rel) => {
                        if rel.as_os_str().is_empty() {
                            work_dir.clone()
                        } else {
                            work_dir.join(rel)
                        }
                    }
                    RemappedWritablePath::ExternalAbs(abs) => abs,
                })
                .collect(),
            None if spec.read_only_rootfs => Vec::new(),
            None => vec![work_dir.clone()],
        };

        Ok(SandboxHandle {
            id,
            kind: SandboxKind::GitWorktree,
            workspace_root: repo_root,
            work_dir,
            branch: Some(branch),
            container_id: None,
            writable_paths,
            denied_paths: spec.denied_paths.clone(),
            network_allowed: spec.network_allowed,
            metadata,
        })
    }

    async fn exec(&self, handle: &SandboxHandle, req: ExecRequest) -> CoreResult<ExecOutput> {
        if handle.kind != SandboxKind::GitWorktree {
            return Err(CoreError::InvalidState(format!(
                "GitWorktreeProvider cannot execute handle kind {:?}",
                handle.kind
            )));
        }

        let effective_denied = remap_denied_paths_for_worktree(
            &handle.workspace_root,
            &handle.work_dir,
            &handle.denied_paths,
        )?;

        let cwd = resolve_confined_path(
            &handle.work_dir,
            &handle.work_dir,
            req.cwd.as_deref(),
            &effective_denied,
        )?;

        let (spec_env, spec_allowlist, read_only_rootfs, tmp_dir, proxy) = {
            let guard = self.provisioned.read().map_err(|_| {
                CoreError::InvalidState("GitWorktreeProvider state lock poisoned".to_owned())
            })?;
            if let Some(state) = guard.get(&handle.id) {
                (
                    state.env.clone(),
                    state.env_allowlist.clone(),
                    state.read_only_rootfs,
                    Some(Arc::clone(&state.tmp_dir)),
                    state.proxy.clone(),
                )
            } else {
                let ro = handle
                    .metadata
                    .get("qioqio.read_only_rootfs")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                (
                    BTreeMap::new(),
                    allowlist_from_metadata(&handle.metadata),
                    ro,
                    None,
                    None,
                )
            }
        };

        let env_map = build_sanitized_env(
            &self.baseline_allowlist,
            &spec_allowlist,
            &spec_env,
            &req.env,
        )?;
        let timeout_ms = req.timeout_ms.or(self.default_timeout_ms);
        let max_output_bytes = req.max_output_bytes.or(self.default_max_output_bytes);
        let git_dir = handle.workspace_root.join(".git");
        let extra_reads = if git_dir.exists() {
            vec![git_dir]
        } else {
            Vec::new()
        };
        let inputs = SandboxPolicyInputs {
            workspace_root: &handle.work_dir,
            work_dir: &handle.work_dir,
            writable_paths: &handle.writable_paths,
            denied_paths: &effective_denied,
            extra_read_paths: &extra_reads,
            network_allowed: handle.network_allowed,
            read_only_rootfs,
            tmp_dir: tmp_dir.as_deref().map(ScopedSandboxTempDir::path),
            cfg: &self.sandbox_config,
        };

        run_sandboxed_exec(
            &req.program,
            &req.args,
            &cwd,
            &env_map,
            req.stdin.as_deref(),
            timeout_ms,
            max_output_bytes,
            &inputs,
            proxy.as_deref(),
        )
        .await
    }

    async fn teardown(&self, handle: &SandboxHandle) -> CoreResult<()> {
        if handle.kind != SandboxKind::GitWorktree {
            return Err(CoreError::InvalidState(format!(
                "GitWorktreeProvider cannot teardown handle kind {:?}",
                handle.kind
            )));
        }

        if handle.workspace_root.exists() {
            if handle.work_dir.exists() {
                let wd_str = handle.work_dir.to_string_lossy().into_owned();
                let _ = run_git(
                    &handle.workspace_root,
                    &["worktree", "remove", "--force", &wd_str],
                )
                .await;
            }
            let _ = run_git(&handle.workspace_root, &["worktree", "prune"]).await;
            if self.delete_branch_on_teardown
                && let Some(branch) = &handle.branch
            {
                let _ = run_git(&handle.workspace_root, &["branch", "-D", branch]).await;
            }
        }

        let mut guard = self.provisioned.write().map_err(|_| {
            CoreError::InvalidState("GitWorktreeProvider state lock poisoned".to_owned())
        })?;
        guard.remove(&handle.id);
        Ok(())
    }
}

#[async_trait]
impl WorktreeMergeQueue for GitWorktreeProvider {
    async fn detect_conflicts(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<ConflictReport> {
        if handle.kind != SandboxKind::GitWorktree {
            return Err(CoreError::InvalidState(format!(
                "detect_conflicts requires GitWorktree handle, got {:?}",
                handle.kind
            )));
        }
        let source_branch = handle.branch.as_deref().ok_or_else(|| {
            CoreError::InvalidState("worktree handle has no branch assigned".to_owned())
        })?;

        let lock = self.repo_merge_lock(&handle.workspace_root)?;
        let _guard = lock.lock().await;
        detect_conflicts_unlocked(&handle.workspace_root, source_branch, target_branch).await
    }

    async fn enqueue_rebase_merge(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<MergeOutcome> {
        if handle.kind != SandboxKind::GitWorktree {
            return Err(CoreError::InvalidState(format!(
                "enqueue_rebase_merge requires GitWorktree handle, got {:?}",
                handle.kind
            )));
        }
        let source_branch = handle.branch.as_deref().ok_or_else(|| {
            CoreError::InvalidState("worktree handle has no branch assigned".to_owned())
        })?;

        let lock = self.repo_merge_lock(&handle.workspace_root)?;
        let _guard = lock.lock().await;

        let (target_code, _, target_err) =
            run_git(&handle.workspace_root, &["rev-parse", "--verify", target_branch]).await?;
        if target_code != 0 {
            return Err(CoreError::NotFound(format!(
                "target branch '{target_branch}' not found: {target_err}"
            )));
        }

        let checked_out_branch = match run_git(
            &handle.workspace_root,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )
        .await?
        {
            (0, out, _) => {
                let name = String::from_utf8_lossy(&out).trim().to_owned();
                if name.is_empty() { None } else { Some(name) }
            }
            _ => None,
        };

        let is_head_alias = target_branch.trim() == "HEAD";
        let effective_target: Option<String> = if is_head_alias {
            checked_out_branch.clone()
        } else {
            Some(
                target_branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(target_branch)
                    .to_owned(),
            )
        };
        let is_detached_head_target = is_head_alias && effective_target.is_none();

        let detached_target_sha = if is_detached_head_target {
            Some(
                git_rev_parse_stdout(&handle.workspace_root, &["rev-parse", "--verify", "HEAD"])
                    .await?,
            )
        } else {
            None
        };

        let wt_status = run_git_ok(&handle.work_dir, &["status", "--porcelain"]).await?;
        if !String::from_utf8_lossy(&wt_status).trim().is_empty() {
            return Err(CoreError::Conflict(format!(
                "worktree '{}' has uncommitted changes; commit or clean before merging",
                handle.work_dir.display()
            )));
        }

        if is_detached_head_target || checked_out_branch.as_deref() == effective_target.as_deref() {
            let root_status =
                run_git_ok(&handle.workspace_root, &["status", "--porcelain"]).await?;
            if !String::from_utf8_lossy(&root_status).trim().is_empty() {
                return Err(CoreError::Conflict(format!(
                    "target repository '{}' checked out on '{}' has uncommitted changes",
                    handle.workspace_root.display(),
                    if is_detached_head_target {
                        "detached HEAD"
                    } else {
                        target_branch
                    }
                )));
            }
        }

        let rebase_target = if let Some(sha) = &detached_target_sha {
            sha.as_str()
        } else {
            effective_target.as_deref().unwrap_or(target_branch)
        };

        let rebase_res = if has_git_identity(&handle.work_dir).await {
            run_git(&handle.work_dir, &["-c", "commit.gpgsign=false", "rebase", rebase_target]).await?
        } else {
            run_git(
                &handle.work_dir,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "user.name=qioqio",
                    "-c",
                    "user.email=qioqio@localhost",
                    "rebase",
                    rebase_target,
                ],
            )
            .await?
        };

        let (rebase_code, _, rebase_err) = rebase_res;
        if rebase_code != 0 {
            let unmerged_bytes = run_git(
                &handle.work_dir,
                &[
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "-z",
                    "--name-only",
                    "--diff-filter=U",
                ],
            )
            .await
            .map(|(_, out, _)| out)
            .unwrap_or_default();

            let _ = run_git(&handle.work_dir, &["rebase", "--abort"]).await;

            let unmerged: Vec<PathBuf> = parse_nul_paths(&unmerged_bytes).into_iter().collect();
            let report = if unmerged.is_empty() {
                detect_conflicts_unlocked(&handle.workspace_root, source_branch, target_branch)
                    .await
                    .unwrap_or_else(|_| ConflictReport {
                        source_branch: source_branch.to_owned(),
                        target_branch: target_branch.to_owned(),
                        conflicting_files: Vec::new(),
                        has_conflicts: true,
                        details: Some(rebase_err.clone()),
                    })
            } else {
                ConflictReport {
                    source_branch: source_branch.to_owned(),
                    target_branch: target_branch.to_owned(),
                    conflicting_files: unmerged,
                    has_conflicts: true,
                    details: Some(rebase_err.clone()),
                }
            };

            return Ok(MergeOutcome {
                merged: false,
                source_branch: source_branch.to_owned(),
                target_branch: target_branch.to_owned(),
                merge_commit: None,
                conflict_report: Some(report),
                message: format!(
                    "rebase of '{source_branch}' onto '{target_branch}' conflicted and was aborted: {rebase_err}"
                ),
            });
        }

        let source_commit = git_rev_parse_stdout(&handle.work_dir, &["rev-parse", "HEAD"]).await?;

        if let Some(old_detached_sha) = &detached_target_sha {
            let current_head =
                git_rev_parse_stdout(&handle.workspace_root, &["rev-parse", "--verify", "HEAD"])
                    .await?;
            if current_head != *old_detached_sha {
                return Err(CoreError::Conflict(format!(
                    "detached HEAD in '{}' moved from '{old_detached_sha}' to '{current_head}' during merge",
                    handle.workspace_root.display()
                )));
            }
            run_git_ok(
                &handle.workspace_root,
                &["merge", "--ff-only", source_branch],
            )
            .await?;
        } else if checked_out_branch.as_deref() == effective_target.as_deref() {
            run_git_ok(
                &handle.workspace_root,
                &["merge", "--ff-only", source_branch],
            )
            .await?;
        } else {
            let short_target = effective_target.as_deref().unwrap_or(target_branch);
            let target_ref = format!("refs/heads/{short_target}");
            let old_target =
                git_rev_parse_stdout(&handle.workspace_root, &["rev-parse", &target_ref]).await?;
            let (anc_code, _, anc_err) = run_git(
                &handle.workspace_root,
                &["merge-base", "--is-ancestor", &old_target, &source_commit],
            )
            .await?;
            if anc_code != 0 {
                return Err(CoreError::Conflict(format!(
                    "cannot fast-forward '{target_branch}' to '{source_commit}': {anc_err}"
                )));
            }
            run_git_ok(
                &handle.workspace_root,
                &["update-ref", &target_ref, &source_commit, &old_target],
            )
            .await?;
        }

        Ok(MergeOutcome {
            merged: true,
            source_branch: source_branch.to_owned(),
            target_branch: target_branch.to_owned(),
            merge_commit: Some(source_commit),
            conflict_report: None,
            message: format!("rebased '{source_branch}' onto '{target_branch}' and fast-forwarded"),
        })
    }
}

/// Resolves the canonical external worktree base directory (`$QIOQIO_WORKTREES_DIR/<repo>` or
/// `$QIOQIO_HOME/worktrees/<repo>`, defaulting to `~/.qioqio/worktrees/<repo>`).
/// Falls back to `<repo_root>/.qioqio-worktrees` when the external location cannot be created
/// or written (e.g. inside a read-only `$HOME` test sandbox).
fn resolve_default_worktree_base(repo_root: &Path) -> PathBuf {
    let fallback = repo_root.join(".qioqio-worktrees");
    let repo_name = repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let repo_slug: String = repo_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(|c| c == '-' || c == '.')
        .to_owned();
    let repo_slug = if repo_slug.is_empty() || repo_slug == "." || repo_slug == ".." {
        "repo".to_owned()
    } else {
        repo_slug
    };

    let candidate_root = if let Ok(raw) = std::env::var("QIOQIO_WORKTREES_DIR")
        && !raw.trim().is_empty()
    {
        Some(PathBuf::from(raw.trim()))
    } else if let Ok(home) = std::env::var("QIOQIO_HOME")
        && !home.trim().is_empty()
    {
        Some(PathBuf::from(home.trim()).join("worktrees"))
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        Some(PathBuf::from(home.trim()).join(".qioqio").join("worktrees"))
    } else {
        None
    };

    let Some(root) = candidate_root else {
        return fallback;
    };
    let candidate = root.join(repo_slug);
    if std::fs::create_dir_all(&candidate).is_err() {
        return fallback;
    }
    let probe = candidate.join(format!(".qioqio-probe-{}", Uuid::new_v4().simple()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            candidate
        }
        Err(_) => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn worktree_provision_policy_failure_does_not_leak_worktree_or_branch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .arg("init")
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["add", "README.md"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=test", "-c", "user.email=test@localhost", "commit", "--no-gpg-sign", "-m", "init"])
                .output()
                .unwrap()
                .status
                .success()
        );

        let wt_base = dir.path().join("worktrees");
        let provider = GitWorktreeProvider::new()
            .with_worktree_base_dir(&wt_base)
            .with_fail_closed(true)
            .with_network_mode(OsNetworkMode::Unrestricted);

        let mut spec = SandboxSpec::local(&repo);
        spec.kind = SandboxKind::GitWorktree;
        spec.network_allowed = true;
        let err = provider.provision(&spec).await.unwrap_err();
        assert!(
            matches!(err, CoreError::SafetyViolation(_)),
            "expected SafetyViolation, got {err:?}"
        );

        // Zero worktrees or qioqio/* branches should have been created on disk.
        let branches = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["branch", "--list", "qioqio/*"])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
            "leaked qioqio/* branch: {}",
            String::from_utf8_lossy(&branches.stdout)
        );
        let entries: Vec<_> = std::fs::read_dir(&wt_base)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(entries.is_empty(), "leaked worktree dir entries: {entries:?}");
    }
}
