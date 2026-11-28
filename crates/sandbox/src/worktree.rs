use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::json;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use qioqio_core::{
    ConflictReport, CoreError, CoreResult, ExecOutput, ExecRequest, MergeOutcome, SandboxHandle,
    SandboxKind, SandboxProvider, SandboxSpec, WorktreeMergeQueue,
};

use crate::local::{
    META_ENV_ALLOWLIST_KEY, allowlist_from_metadata, build_sanitized_env,
    canonicalize_with_nonexistent_tail, normalize_lexical, resolve_confined_path,
};
use crate::net_proxy::ScopedNetProxy;
use crate::os_sandbox::{
    LocalSandboxConfig, OsNetworkMode, SandboxPolicyInputs, ScopedSandboxTempDir,
    ensure_os_sandbox_supported, maybe_start_scoped_proxy, run_sandboxed_exec,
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

pub(crate) async fn run_git(dir: &Path, args: &[&str]) -> CoreResult<(i32, Vec<u8>, String)> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound("git executable not found in PATH".to_owned())
            } else {
                CoreError::Io(err)
            }
        })?;
    let code = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Ok((code, output.stdout, stderr))
}

async fn run_git_ok(dir: &Path, args: &[&str]) -> CoreResult<Vec<u8>> {
    let (code, stdout, stderr) = run_git(dir, args).await?;
    if code != 0 {
        return Err(CoreError::Sandbox(format!(
            "git {} failed (exit={code}): {stderr}",
            args.join(" ")
        )));
    }
    Ok(stdout)
}

async fn git_rev_parse_stdout(dir: &Path, args: &[&str]) -> CoreResult<String> {
    let bytes = run_git_ok(dir, args).await?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn ensure_exclude_entry(git_common_dir: &Path, entry: &str) -> CoreResult<()> {
    let info_dir = git_common_dir.join("info");
    std::fs::create_dir_all(&info_dir)?;
    let exclude_path = info_dir.join("exclude");
    let existing = match std::fs::read_to_string(&exclude_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if existing.lines().any(|line| line.trim() == entry) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    std::fs::write(&exclude_path, updated)?;
    Ok(())
}

fn parse_nul_paths(bytes: &[u8]) -> BTreeSet<PathBuf> {
    bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| PathBuf::from(String::from_utf8_lossy(slice).into_owned()))
        .collect()
}

async fn has_git_identity(dir: &Path) -> bool {
    let name_ok = run_git(dir, &["config", "--get", "user.name"])
        .await
        .is_ok_and(|(c, out, _)| c == 0 && !String::from_utf8_lossy(&out).trim().is_empty());
    let email_ok = run_git(dir, &["config", "--get", "user.email"])
        .await
        .is_ok_and(|(c, out, _)| c == 0 && !String::from_utf8_lossy(&out).trim().is_empty());
    name_ok && email_ok
}

async fn detect_conflicts_unlocked(
    repo_root: &Path,
    source_branch: &str,
    target_branch: &str,
) -> CoreResult<ConflictReport> {
    let (target_code, _, target_err) =
        run_git(repo_root, &["rev-parse", "--verify", target_branch]).await?;
    if target_code != 0 {
        return Err(CoreError::NotFound(format!(
            "target branch '{target_branch}' not found: {target_err}"
        )));
    }

    let (src_code, _, src_err) =
        run_git(repo_root, &["rev-parse", "--verify", source_branch]).await?;
    if src_code != 0 {
        return Err(CoreError::NotFound(format!(
            "source branch '{source_branch}' not found: {src_err}"
        )));
    }

    let (base_code, base_out, base_err) =
        run_git(repo_root, &["merge-base", target_branch, source_branch]).await?;
    if base_code != 0 {
        return Err(CoreError::Conflict(format!(
            "no common merge-base between '{target_branch}' and '{source_branch}': {base_err}"
        )));
    }
    let merge_base = String::from_utf8_lossy(&base_out).trim().to_owned();

    let source_range = format!("{merge_base}..{source_branch}");
    let target_range = format!("{merge_base}..{target_branch}");

    let src_bytes = run_git_ok(
        repo_root,
        &["-c", "core.quotepath=false", "diff", "-z", "--name-only", &source_range],
    )
    .await?;
    let tgt_bytes = run_git_ok(
        repo_root,
        &["-c", "core.quotepath=false", "diff", "-z", "--name-only", &target_range],
    )
    .await?;

    let src_files = parse_nul_paths(&src_bytes);
    let tgt_files = parse_nul_paths(&tgt_bytes);
    let conflicting_files: Vec<PathBuf> = src_files.intersection(&tgt_files).cloned().collect();
    let has_conflicts = !conflicting_files.is_empty();
    let details = has_conflicts.then(|| {
        let joined: Vec<String> = conflicting_files
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        format!(
            "both '{source_branch}' and '{target_branch}' modified: {}",
            joined.join(", ")
        )
    });

    Ok(ConflictReport {
        source_branch: source_branch.to_owned(),
        target_branch: target_branch.to_owned(),
        conflicting_files,
        has_conflicts,
        details,
    })
}

fn remap_denied_paths_for_worktree(
    workspace_root: &Path,
    work_dir: &Path,
    denied_paths: &[PathBuf],
) -> CoreResult<Vec<PathBuf>> {
    let norm_ws = canonicalize_with_nonexistent_tail(workspace_root)?;
    let lex_ws = normalize_lexical(workspace_root);
    let norm_wd = canonicalize_with_nonexistent_tail(work_dir)?;
    let mut out = Vec::with_capacity(denied_paths.len() * 2);

    for denied in denied_paths {
        if denied.is_absolute() {
            let norm_denied = canonicalize_with_nonexistent_tail(denied)?;
            out.push(norm_denied.clone());
            if let Ok(rel) = norm_denied.strip_prefix(&norm_ws) {
                out.push(norm_wd.join(rel));
            } else {
                let lex_denied = normalize_lexical(denied);
                if let Ok(rel) = lex_denied.strip_prefix(&lex_ws) {
                    out.push(norm_wd.join(rel));
                }
            }
        } else {
            out.push(denied.clone());
            let ws_joined = canonicalize_with_nonexistent_tail(&norm_ws.join(denied))?;
            if let Ok(rel) = ws_joined.strip_prefix(&norm_ws) {
                out.push(norm_wd.join(rel));
            }
        }
    }

    Ok(out)
}

fn remap_writable_paths_for_worktree(
    workspace_root: &Path,
    repo_root: &Path,
    writable_paths: &[PathBuf],
) -> CoreResult<Vec<RemappedWritablePath>> {
    let norm_ws = canonicalize_with_nonexistent_tail(workspace_root)?;
    let lex_ws = normalize_lexical(workspace_root);
    let norm_repo = canonicalize_with_nonexistent_tail(repo_root)?;
    let lex_repo = normalize_lexical(repo_root);
    let mut mapped = Vec::with_capacity(writable_paths.len());

    for wp in writable_paths {
        if wp.as_os_str().is_empty() || wp.to_string_lossy().contains('\0') {
            return Err(CoreError::SafetyViolation(
                "writable_path must be non-empty and must not contain NUL bytes".to_owned(),
            ));
        }

        let item = if wp.is_absolute() {
            let norm_wp = canonicalize_with_nonexistent_tail(wp)?;
            if let Ok(r) = norm_wp.strip_prefix(&norm_repo) {
                RemappedWritablePath::WorktreeRel(r.to_path_buf())
            } else if let Ok(r) = norm_wp.strip_prefix(&norm_ws) {
                RemappedWritablePath::WorktreeRel(r.to_path_buf())
            } else {
                let lex_wp = normalize_lexical(wp);
                if let Ok(r) = lex_wp.strip_prefix(&lex_repo) {
                    RemappedWritablePath::WorktreeRel(r.to_path_buf())
                } else if let Ok(r) = lex_wp.strip_prefix(&lex_ws) {
                    RemappedWritablePath::WorktreeRel(r.to_path_buf())
                } else {
                    RemappedWritablePath::ExternalAbs(norm_wp)
                }
            }
        } else {
            let lex_joined = normalize_lexical(&norm_ws.join(wp));
            if !lex_joined.starts_with(&norm_ws) && !lex_joined.starts_with(&norm_repo) {
                return Err(CoreError::SafetyViolation(format!(
                    "writable_path '{}' escapes workspace root '{}'",
                    wp.display(),
                    norm_ws.display()
                )));
            }
            let norm_joined = canonicalize_with_nonexistent_tail(&norm_ws.join(wp))?;
            if !norm_joined.starts_with(&norm_repo) {
                return Err(CoreError::SafetyViolation(format!(
                    "writable_path '{}' resolves to '{}' outside git worktree repo '{}'",
                    wp.display(),
                    norm_joined.display(),
                    norm_repo.display()
                )));
            }
            let rel = norm_joined
                .strip_prefix(&norm_repo)
                .map(Path::to_path_buf)
                .map_err(|_| {
                    CoreError::SafetyViolation(format!(
                        "writable_path '{}' escapes git worktree repo '{}'",
                        wp.display(),
                        norm_repo.display()
                    ))
                })?;
            RemappedWritablePath::WorktreeRel(rel)
        };

        if !mapped.contains(&item) {
            mapped.push(item);
        }
    }

    Ok(mapped)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RemappedWritablePath {
    WorktreeRel(PathBuf),
    ExternalAbs(PathBuf),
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
            None => repo_root.join(".qioqio-worktrees"),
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

        run_git_ok(
            &repo_root,
            &["worktree", "add", "-b", &branch, &work_dir_str, "HEAD"],
        )
        .await?;

        let work_dir = std::fs::canonicalize(&work_dir_raw)?;
        let tmp_dir = Arc::new(ScopedSandboxTempDir::create()?);
        let proxy = maybe_start_scoped_proxy(spec.network_allowed, &self.sandbox_config)
            .await?
            .map(Arc::new);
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
            run_git(&handle.work_dir, &["rebase", rebase_target]).await?
        } else {
            run_git(
                &handle.work_dir,
                &[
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
