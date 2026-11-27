use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::Instant;

use qioqio_core::{
    CoreError, ExecRequest, SandboxHandle, SandboxKind, SandboxProvider, SandboxSpec,
    SnapshotCapable, SnapshotId, WorktreeMergeQueue,
};
use qioqio_sandbox::{
    DockerConfig, DockerMount, DockerNetworkPolicy, FirecrackerSnapshotConfig,
    FirecrackerSnapshotStub, GitWorktreeProvider, LocalProcessProvider, NoopSnapshotProvider,
    OverlayFsSnapshotConfig, OverlayFsSnapshotStub, WorktreeSnapshotProvider,
    build_docker_exec_args, build_docker_rm_args, build_docker_run_args, validate_docker_args,
};
use tempfile::TempDir;

fn git_cmd(dir: &Path, args: &[&str]) -> String {
    let out = StdCommand::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_git_repo(dir: &Path) {
    git_cmd(dir, &["init", "-b", "main"]);
    git_cmd(dir, &["config", "user.name", "Test User"]);
    git_cmd(dir, &["config", "user.email", "test@example.com"]);
    std::fs::write(dir.join("README.md"), "initial\n").unwrap();
    git_cmd(dir, &["add", "README.md"]);
    git_cmd(dir, &["commit", "-m", "initial commit"]);
}

#[tokio::test]
async fn local_provider_provision_teardown_and_boundary_enforcement() {
    let provider = LocalProcessProvider::new();
    let root_tmp = TempDir::new().unwrap();
    let outside_tmp = TempDir::new().unwrap();

    // Non-existent workspace_root fails.
    let missing_spec = SandboxSpec::local(root_tmp.path().join("does-not-exist"));
    assert!(matches!(
        provider.provision(&missing_spec).await,
        Err(CoreError::NotFound(_))
    ));

    // File workspace_root fails.
    let file_path = root_tmp.path().join("file.txt");
    std::fs::write(&file_path, "hi").unwrap();
    let file_spec = SandboxSpec::local(&file_path);
    assert!(matches!(
        provider.provision(&file_spec).await,
        Err(CoreError::Sandbox(_))
    ));

    let ws = root_tmp.path().join("ws");
    let sub = ws.join("sub");
    let denied_existing = ws.join("secrets");
    let denied_missing = ws.join("missing_secret_dir");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&denied_existing).unwrap();
    symlink(outside_tmp.path(), ws.join("escape_link")).unwrap();
    symlink(
        outside_tmp.path().join("nonexistent_target"),
        ws.join("dangling_escape"),
    )
    .unwrap();

    let mut spec = SandboxSpec::local(&ws);
    spec.denied_paths = vec![denied_existing.clone(), denied_missing.clone()];
    let handle = provider.provision(&spec).await.unwrap();

    // Valid subdir succeeds.
    let mut ok_req = ExecRequest::new("pwd", vec![]);
    ok_req.cwd = Some(PathBuf::from("sub"));
    let out = provider.exec(&handle, ok_req).await.unwrap();
    assert_eq!(out.exit_code, 0);
    assert_eq!(
        PathBuf::from(out.stdout.trim()),
        std::fs::canonicalize(&sub).unwrap()
    );

    // `..` traversal outside workspace -> SafetyViolation.
    let mut escape_req = ExecRequest::new("pwd", vec![]);
    escape_req.cwd = Some(PathBuf::from("../.."));
    assert!(matches!(
        provider.exec(&handle, escape_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Non-existent subpath with `..` escape -> SafetyViolation.
    let mut missing_escape = ExecRequest::new("pwd", vec![]);
    missing_escape.cwd = Some(PathBuf::from("missing/../../outside"));
    assert!(matches!(
        provider.exec(&handle, missing_escape).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Non-existent in-bounds subpath -> NotFound (NOT SafetyViolation).
    let mut missing_inbounds = ExecRequest::new("pwd", vec![]);
    missing_inbounds.cwd = Some(PathBuf::from("sub/does_not_exist"));
    assert!(matches!(
        provider.exec(&handle, missing_inbounds).await,
        Err(CoreError::NotFound(_))
    ));

    // Existing symlink outside root -> SafetyViolation.
    let mut sym_req = ExecRequest::new("pwd", vec![]);
    sym_req.cwd = Some(PathBuf::from("escape_link"));
    assert!(matches!(
        provider.exec(&handle, sym_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Dangling symlink outside root -> SafetyViolation.
    let mut dangling_req = ExecRequest::new("pwd", vec![]);
    dangling_req.cwd = Some(PathBuf::from("dangling_escape/sub"));
    assert!(matches!(
        provider.exec(&handle, dangling_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Denied existing and non-existent paths -> SafetyViolation.
    let mut denied_req = ExecRequest::new("pwd", vec![]);
    denied_req.cwd = Some(denied_existing);
    assert!(matches!(
        provider.exec(&handle, denied_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    let mut denied_missing_req = ExecRequest::new("pwd", vec![]);
    denied_missing_req.cwd = Some(denied_missing);
    assert!(matches!(
        provider.exec(&handle, denied_missing_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Teardown preserves workspace_root.
    provider.teardown(&handle).await.unwrap();
    assert!(ws.exists());
}

#[tokio::test]
async fn local_provider_env_sanitization_stdin_timeout_and_truncation() {
    let tmp = TempDir::new().unwrap();
    let provider = LocalProcessProvider::new();

    // Note: in Rust 2024 edition `set_var` is unsafe, and `unsafe_code = "forbid"` is set!
    // So we test parent environment stripping against a real existing host var (e.g., HOME or USER)
    // and test allowlist with PATH / PWD / whatever is present in host env.
    let host_home_present = std::env::var_os("HOME").is_some();

    let mut spec = SandboxSpec::local(tmp.path());
    spec.env_allowlist = vec!["USER".to_owned()];
    spec.env.insert("SPEC_ONLY".to_owned(), "from_spec".to_owned());
    spec.env.insert("SHARED".to_owned(), "spec_val".to_owned());
    let handle = provider.provision(&spec).await.unwrap();

    let mut req = ExecRequest::new(
        "sh",
        vec![
            "-c".to_owned(),
            "printf 'HOME=%s|SPEC=%s|SHARED=%s|REQ=%s' \"$HOME\" \"$SPEC_ONLY\" \"$SHARED\" \"$REQ_ONLY\"".to_owned(),
        ],
    );
    req.env.insert("SHARED".to_owned(), "req_override".to_owned());
    req.env.insert("REQ_ONLY".to_owned(), "from_req".to_owned());
    let out = provider.exec(&handle, req).await.unwrap();
    assert_eq!(out.exit_code, 0);
    if host_home_present {
        assert!(out.stdout.starts_with("HOME=|"), "HOME must be stripped: {}", out.stdout);
    }
    assert!(out.stdout.contains("SPEC=from_spec|"));
    assert!(out.stdout.contains("SHARED=req_override|"));
    assert!(out.stdout.contains("REQ=from_req"));

    // Stdin forwarding.
    let mut stdin_req = ExecRequest::new("cat", vec![]);
    stdin_req.stdin = Some("hello-via-stdin".to_owned());
    let stdin_out = provider.exec(&handle, stdin_req).await.unwrap();
    assert_eq!(stdin_out.stdout, "hello-via-stdin");

    // Timeout kill & reap.
    let mut timeout_req = ExecRequest::new("sleep", vec!["10".to_owned()]);
    timeout_req.timeout_ms = Some(100);
    let started = Instant::now();
    let t_out = provider.exec(&handle, timeout_req).await.unwrap();
    assert!(t_out.timed_out);
    assert!(started.elapsed().as_millis() < 3000);

    // UTF-8 safe max_output_bytes truncation.
    let mut trunc_req = ExecRequest::new(
        "sh",
        vec![
            "-c".to_owned(),
            "printf '你好你好你好你好你好'; printf 'err_err_err' >&2".to_owned(),
        ],
    );
    trunc_req.max_output_bytes = Some(10);
    let trunc_out = provider.exec(&handle, trunc_req).await.unwrap();
    assert!(trunc_out.truncated);
    assert!(trunc_out.stdout.len() + trunc_out.stderr.len() <= 10);
}

#[tokio::test]
async fn git_worktree_provider_lifecycle_and_confinement() {
    let non_git = TempDir::new().unwrap();
    let provider = GitWorktreeProvider::new();
    let mut spec = SandboxSpec::local(non_git.path());
    spec.kind = SandboxKind::GitWorktree;
    assert!(matches!(
        provider.provision(&spec).await,
        Err(CoreError::Sandbox(_))
    ));

    // Empty repo without commits -> InvalidState.
    let empty_git = TempDir::new().unwrap();
    git_cmd(empty_git.path(), &["init", "-b", "main"]);
    spec.workspace_root = empty_git.path().to_path_buf();
    assert!(matches!(
        provider.provision(&spec).await,
        Err(CoreError::InvalidState(_))
    ));

    // Real git repo with initial commit.
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    spec.workspace_root = repo.path().to_path_buf();

    let handle = provider.provision(&spec).await.unwrap();
    assert!(handle.work_dir.exists());
    assert!(handle.branch.as_deref().unwrap().starts_with("qioqio/"));
    // Main repo status remains clean (.qioqio-worktrees/ excluded via .git/info/exclude).
    assert_eq!(git_cmd(repo.path(), &["status", "--porcelain"]), "");

    // Exec inside worktree succeeds.
    let out = provider
        .exec(&handle, ExecRequest::new("pwd", vec![]))
        .await
        .unwrap();
    assert_eq!(PathBuf::from(out.stdout.trim()), handle.work_dir);

    // Exec attempting to escape worktree into main repo fails with SafetyViolation.
    let mut escape = ExecRequest::new("pwd", vec![]);
    escape.cwd = Some(repo.path().to_path_buf());
    assert!(matches!(
        provider.exec(&handle, escape).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Teardown removes worktree and branch, idempotently.
    let wd = handle.work_dir.clone();
    let branch = handle.branch.clone().unwrap();
    provider.teardown(&handle).await.unwrap();
    provider.teardown(&handle).await.unwrap();
    assert!(!wd.exists());
    assert_eq!(git_cmd(repo.path(), &["branch", "--list", &branch]), "");
}

#[tokio::test]
async fn git_worktree_merge_queue_conflicts_parallel_and_abort() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    std::fs::write(repo.path().join("shared.txt"), "line1\nline2\n").unwrap();
    git_cmd(repo.path(), &["add", "shared.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "add shared.txt"]);

    let provider = GitWorktreeProvider::new();
    let mut spec = SandboxSpec::local(repo.path());
    spec.kind = SandboxKind::GitWorktree;

    let h1 = provider.provision(&spec).await.unwrap();
    let h2 = provider.provision(&spec).await.unwrap();

    // Disjoint edits -> no conflicts, concurrent enqueue_rebase_merge both succeed!
    std::fs::write(h1.work_dir.join("a.txt"), "from agent 1\n").unwrap();
    git_cmd(&h1.work_dir, &["add", "a.txt"]);
    git_cmd(&h1.work_dir, &["commit", "-m", "agent 1 adds a.txt"]);

    std::fs::write(h2.work_dir.join("b.txt"), "from agent 2\n").unwrap();
    git_cmd(&h2.work_dir, &["add", "b.txt"]);
    git_cmd(&h2.work_dir, &["commit", "-m", "agent 2 adds b.txt"]);

    let rep1 = provider.detect_conflicts(&h1, "main").await.unwrap();
    assert!(!rep1.has_conflicts);

    let (m1, m2) = tokio::join!(
        provider.enqueue_rebase_merge(&h1, "main"),
        provider.enqueue_rebase_merge(&h2, "main")
    );
    let m1 = m1.unwrap();
    let m2 = m2.unwrap();
    assert!(m1.merged);
    assert!(m2.merged);
    assert!(repo.path().join("a.txt").exists());
    assert!(repo.path().join("b.txt").exists());

    // Now test conflict detection + rebase --abort on overlapping line edits.
    let h3 = provider.provision(&spec).await.unwrap();
    let h4 = provider.provision(&spec).await.unwrap();

    std::fs::write(h3.work_dir.join("shared.txt"), "agent3_line1\nline2\n").unwrap();
    git_cmd(&h3.work_dir, &["add", "shared.txt"]);
    git_cmd(&h3.work_dir, &["commit", "-m", "agent 3 edits shared.txt"]);

    std::fs::write(h4.work_dir.join("shared.txt"), "agent4_line1\nline2\n").unwrap();
    git_cmd(&h4.work_dir, &["add", "shared.txt"]);
    git_cmd(&h4.work_dir, &["commit", "-m", "agent 4 edits shared.txt"]);

    let m3 = provider.enqueue_rebase_merge(&h3, "main").await.unwrap();
    assert!(m3.merged);

    let conflict = provider.detect_conflicts(&h4, "main").await.unwrap();
    assert!(conflict.has_conflicts);
    assert!(conflict.conflicting_files.contains(&PathBuf::from("shared.txt")));

    let m4 = provider.enqueue_rebase_merge(&h4, "main").await.unwrap();
    assert!(!m4.merged);
    let c_report = m4.conflict_report.expect("conflict report");
    assert!(c_report.has_conflicts);
    assert!(c_report.conflicting_files.contains(&PathBuf::from("shared.txt")));
    // Verify rebase --abort left h4 completely clean and NOT stuck in REBASE_HEAD.
    assert_eq!(git_cmd(&h4.work_dir, &["status", "--porcelain"]), "");
    assert!(!h4.work_dir.join(".git/rebase-merge").exists());

    // Dirty worktree fails merge cleanly with CoreError::Conflict.
    std::fs::write(h4.work_dir.join("dirty.txt"), "uncommitted").unwrap();
    assert!(matches!(
        provider.enqueue_rebase_merge(&h4, "main").await,
        Err(CoreError::Conflict(_))
    ));

    provider.teardown(&h1).await.unwrap();
    provider.teardown(&h2).await.unwrap();
    provider.teardown(&h3).await.unwrap();
    provider.teardown(&h4).await.unwrap();
}

#[test]
fn docker_provider_offline_args_and_adversarial_socket_rejection() {
    let ws = TempDir::new().unwrap();
    let mut spec = SandboxSpec::local(ws.path());
    spec.kind = SandboxKind::Docker;
    spec.docker_image = Some("rust:1.99".to_owned());
    spec.network_allowed = false;
    spec.read_only_rootfs = true;
    spec.cpu_limit = Some(1.5);
    spec.memory_limit_mb = Some(512);
    spec.denied_paths.push(ws.path().join(".env"));

    let cfg = DockerConfig {
        pids_limit: Some(128),
        ..DockerConfig::default()
    };

    let run_args = build_docker_run_args(&spec, &cfg, "qioqio-test-1").unwrap();
    assert!(run_args.contains(&"--network=none".to_owned()));
    assert!(run_args.contains(&"--read-only".to_owned()));
    assert!(run_args.contains(&"--cap-drop=ALL".to_owned()));
    assert!(run_args.contains(&"--security-opt=no-new-privileges".to_owned()));
    assert!(run_args.contains(&"--cpus=1.5".to_owned()));
    assert!(run_args.contains(&"--memory=512m".to_owned()));
    assert!(run_args.contains(&"--pids-limit=128".to_owned()));
    assert!(run_args.contains(&"rust:1.99".to_owned()));

    // Network bridge & custom policy.
    spec.network_allowed = true;
    let bridge_args = build_docker_run_args(&spec, &cfg, "qioqio-test-2").unwrap();
    assert!(bridge_args.contains(&"--network=bridge".to_owned()));

    let custom_cfg = DockerConfig {
        network_policy: Some(DockerNetworkPolicy::Custom("isolated-net".to_owned())),
        ..cfg.clone()
    };
    let custom_args = build_docker_run_args(&spec, &custom_cfg, "qioqio-test-3").unwrap();
    assert!(custom_args.contains(&"--network=isolated-net".to_owned()));

    // Build exec & rm args + cwd confinement.
    let handle = SandboxHandle {
        id: "id1".to_owned(),
        kind: SandboxKind::Docker,
        workspace_root: ws.path().to_path_buf(),
        work_dir: PathBuf::from("/workspace"),
        branch: None,
        container_id: Some("cid-123".to_owned()),
        writable_paths: vec![ws.path().to_path_buf()],
        denied_paths: vec![ws.path().join(".env")],
        network_allowed: false,
        metadata: BTreeMap::new(),
    };
    let mut exec_req = ExecRequest::new("cargo", vec!["test".to_owned()]);
    exec_req.cwd = Some(PathBuf::from("crates/core"));
    let exec_args = build_docker_exec_args(&handle, &exec_req, Path::new("/workspace")).unwrap();
    assert!(exec_args.contains(&"/workspace/crates/core".to_owned()));
    assert!(exec_args.contains(&"cid-123".to_owned()));

    let mut escape_exec = ExecRequest::new("ls", vec![]);
    escape_exec.cwd = Some(PathBuf::from("../../etc"));
    assert!(matches!(
        build_docker_exec_args(&handle, &escape_exec, Path::new("/workspace")),
        Err(CoreError::SafetyViolation(_))
    ));

    let mut denied_exec = ExecRequest::new("cat", vec![]);
    denied_exec.cwd = Some(ws.path().join(".env"));
    assert!(matches!(
        build_docker_exec_args(&handle, &denied_exec, Path::new("/workspace")),
        Err(CoreError::SafetyViolation(_))
    ));

    assert_eq!(
        build_docker_rm_args("cid-123").unwrap(),
        vec!["rm", "-f", "cid-123"]
    );

    // Adversarial docker.sock checks.
    let bad_arg_vectors: Vec<Vec<&str>> = vec![
        vec!["run", "-v", "/var/run/docker.sock:/var/run/docker.sock", "alpine"],
        vec!["run", "-v/var/run/docker.sock:/sock", "alpine"],
        vec!["run", "--volume=/run/docker.sock:/sock", "alpine"],
        vec!["run", "--volume", "/var/run/DOCKER.SOCK:/sock", "alpine"],
        vec![
            "run",
            "--mount",
            "type=bind,source=/var/run/docker.sock,target=/sock",
            "alpine",
        ],
        vec![
            "run",
            "--mount=type=bind,src=/var/run/docker%2esock,dst=/sock",
            "alpine",
        ],
        vec!["run", "-v", "/var/run/foo/../docker.sock:/sock", "alpine"],
        vec!["run", "-v", "/var/run:/host_run", "alpine"],
        vec!["run", "-v", "/run:/host_run", "alpine"],
        vec!["run", "-v", "/:/host_root", "alpine"],
        vec!["run", "-e", "DOCKER_HOST=unix:///var/run/docker%2esock", "alpine"],
    ];
    for vec_ref in bad_arg_vectors {
        let args: Vec<String> = vec_ref.into_iter().map(str::to_owned).collect();
        assert!(
            matches!(validate_docker_args(&args), Err(CoreError::SafetyViolation(_))),
            "expected SafetyViolation for {:?}",
            args
        );
    }

    // Host symlink pointing to a docker.sock file AND directory containing docker.sock.
    let sock_dir = TempDir::new().unwrap();
    let real_sock = sock_dir.path().join("docker.sock");
    std::fs::write(&real_sock, "").unwrap();
    let link_to_sock = sock_dir.path().join("innocent.sock");
    symlink(&real_sock, &link_to_sock).unwrap();

    let mut bad_cfg_symlink = DockerConfig::default();
    bad_cfg_symlink.extra_mounts.push(DockerMount {
        source: link_to_sock,
        target: PathBuf::from("/tmp/innocent"),
        read_only: true,
    });
    assert!(matches!(
        build_docker_run_args(&spec, &bad_cfg_symlink, "qioqio-sym"),
        Err(CoreError::SafetyViolation(_))
    ));

    let mut bad_cfg_dir = DockerConfig::default();
    bad_cfg_dir.extra_mounts.push(DockerMount {
        source: sock_dir.path().to_path_buf(),
        target: PathBuf::from("/tmp/sockdir"),
        read_only: true,
    });
    assert!(matches!(
        build_docker_run_args(&spec, &bad_cfg_dir, "qioqio-dir"),
        Err(CoreError::SafetyViolation(_))
    ));
}

#[tokio::test]
async fn snapshot_providers_noop_worktree_and_stubs() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    std::fs::write(repo.path().join("tracked.txt"), "v1\n").unwrap();
    git_cmd(repo.path(), &["add", "tracked.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "add tracked.txt"]);

    let local_provider = LocalProcessProvider::new();
    let handle = local_provider
        .provision(&SandboxSpec::local(repo.path()))
        .await
        .unwrap();

    // NoopSnapshotProvider.
    let noop = NoopSnapshotProvider::new();
    let noop_info = noop.fork_snapshot(&handle, Some("noop")).await.unwrap();
    noop.restore_snapshot(&handle, &noop_info.id).await.unwrap();
    noop.discard_snapshot(&handle, &noop_info.id).await.unwrap();

    // WorktreeSnapshotProvider: clean snapshot -> new commit -> restore reverts commit.
    let snap_provider = WorktreeSnapshotProvider::new();
    let clean_snap = snap_provider
        .fork_snapshot(&handle, Some("clean-v1"))
        .await
        .unwrap();
    let v1_head = git_cmd(repo.path(), &["rev-parse", "HEAD"]);

    std::fs::write(repo.path().join("tracked.txt"), "v2_committed\n").unwrap();
    git_cmd(repo.path(), &["add", "tracked.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "v2"]);
    assert_ne!(git_cmd(repo.path(), &["rev-parse", "HEAD"]), v1_head);

    snap_provider
        .restore_snapshot(&handle, &clean_snap.id)
        .await
        .unwrap();
    assert_eq!(git_cmd(repo.path(), &["rev-parse", "HEAD"]), v1_head);
    assert_eq!(
        std::fs::read_to_string(repo.path().join("tracked.txt")).unwrap(),
        "v1\n"
    );

    // Dirty + untracked snapshot -> mutate/delete -> restore preserves HEAD and dirty/untracked state!
    std::fs::write(repo.path().join("tracked.txt"), "v1_dirty\n").unwrap();
    std::fs::write(repo.path().join("untracked.txt"), "untracked_data\n").unwrap();
    let dirty_snap = snap_provider
        .fork_snapshot(&handle, Some("dirty-state"))
        .await
        .unwrap();

    std::fs::write(repo.path().join("tracked.txt"), "ruined\n").unwrap();
    std::fs::remove_file(repo.path().join("untracked.txt")).unwrap();
    std::fs::write(repo.path().join("extra.txt"), "garbage\n").unwrap();

    snap_provider
        .restore_snapshot(&handle, &dirty_snap.id)
        .await
        .unwrap();
    assert_eq!(git_cmd(repo.path(), &["rev-parse", "HEAD"]), v1_head);
    assert_eq!(
        std::fs::read_to_string(repo.path().join("tracked.txt")).unwrap(),
        "v1_dirty\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("untracked.txt")).unwrap(),
        "untracked_data\n"
    );
    assert!(!repo.path().join("extra.txt").exists());

    // Discard snapshot removes ref and subsequent restore fails with NotFound.
    snap_provider
        .discard_snapshot(&handle, &dirty_snap.id)
        .await
        .unwrap();
    assert!(matches!(
        snap_provider.restore_snapshot(&handle, &dirty_snap.id).await,
        Err(CoreError::NotFound(_))
    ));

    // OverlayFS & Firecracker stubs validate config and return explicit Sandbox errors.
    let overlay_stub = OverlayFsSnapshotStub::new(OverlayFsSnapshotConfig {
        lower_dir: PathBuf::from("/var/lib/qioqio/lower"),
        upper_dir: PathBuf::from("/var/lib/qioqio/upper"),
        work_dir: PathBuf::from("/var/lib/qioqio/work"),
        merged_dir: PathBuf::from("/var/lib/qioqio/merged"),
    })
    .unwrap();
    assert!(matches!(
        overlay_stub.fork_snapshot(&handle, None).await,
        Err(CoreError::Sandbox(_))
    ));
    assert!(matches!(
        overlay_stub
            .restore_snapshot(&handle, &SnapshotId::new())
            .await,
        Err(CoreError::Sandbox(_))
    ));
    assert!(matches!(
        overlay_stub
            .discard_snapshot(&handle, &SnapshotId::new())
            .await,
        Err(CoreError::Sandbox(_))
    ));

    let fc_stub = FirecrackerSnapshotStub::new(FirecrackerSnapshotConfig {
        api_socket_path: PathBuf::from("/run/firecracker.socket"),
        snapshot_dir: PathBuf::from("/var/lib/qioqio/fc"),
        mem_file_name: "vm.mem".to_owned(),
        state_file_name: "vm.state".to_owned(),
    })
    .unwrap();
    assert!(matches!(
        fc_stub.fork_snapshot(&handle, None).await,
        Err(CoreError::Sandbox(_))
    ));

    // Invalid relative path rejected on stub config.
    assert!(matches!(
        FirecrackerSnapshotStub::new(FirecrackerSnapshotConfig {
            api_socket_path: PathBuf::from("relative.sock"),
            snapshot_dir: PathBuf::from("/var/lib/qioqio/fc"),
            mem_file_name: "vm.mem".to_owned(),
            state_file_name: "vm.state".to_owned(),
        }),
        Err(CoreError::InvalidState(_))
    ));
}

#[test]
fn docker_provider_blocks_combined_flags_ancestor_mounts_recursive_encoding_writable_traversal_and_noncanonical_denied() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::create_dir_all(ws.join("out")).unwrap();

    let sock_dir = TempDir::new().unwrap();
    let real_sock = sock_dir.path().join("docker.sock");
    std::fs::write(&real_sock, "").unwrap();
    let link_to_sock = sock_dir.path().join("innocent.sock");
    symlink(&real_sock, &link_to_sock).unwrap();

    let link_to_var_run = tmp.path().join("link_var_run");
    symlink("/var/run", &link_to_var_run).unwrap();

    let bad_vectors: Vec<Vec<String>> = vec![
        vec!["run".into(), "-dv".into(), "/var/run:/s".into(), "alpine".into()],
        vec!["run".into(), "-iv/var/run:/s".into(), "alpine".into()],
        vec!["run".into(), "-dv=/var/run:/s".into(), "alpine".into()],
        vec!["run".into(), "-tv".into(), "/:/s".into(), "alpine".into()],
        vec!["run".into(), "-dv".into(), format!("{}:/s", link_to_sock.display()), "alpine".into()],
        vec!["run".into(), "-v".into(), format!("{}:/s", link_to_var_run.display()), "alpine".into()],
        vec!["run".into(), "-v".into(), "/var:/s".into(), "alpine".into()],
        vec!["run".into(), "-v".into(), "/var/:/s".into(), "alpine".into()],
        vec!["run".into(), "-v".into(), "/var/run/..:/s".into(), "alpine".into()],
        vec!["run".into(), "-v".into(), "/var/run/docker%2525252esock:/s".into(), "alpine".into()],
        vec!["run".into(), "-e".into(), "DOCKER_HOST=unix:///var/run/docker%2525252esock".into(), "alpine".into()],
    ];

    for args in bad_vectors {
        assert!(
            matches!(validate_docker_args(&args), Err(CoreError::SafetyViolation(_))),
            "expected SafetyViolation for {:?}",
            args
        );
    }

    // Legitimate flags containing 'v' inside another flag's value must still pass.
    let ok_args: Vec<String> = vec![
        "run".into(),
        "-w".into(),
        "/workspace".into(),
        "-eVAR_NAME=v".into(),
        "alpine".into(),
    ];
    validate_docker_args(&ok_args).unwrap();

    // spec.writable_paths traversal outside workspace_root fails closed.
    let mut spec_traversal = SandboxSpec::local(&ws);
    spec_traversal.kind = SandboxKind::Docker;
    spec_traversal.writable_paths.push(ws.join("sub/../../etc"));
    assert!(matches!(
        build_docker_run_args(&spec_traversal, &DockerConfig::default(), "qioqio-trav"),
        Err(CoreError::SafetyViolation(_))
    ));

    // spec.writable_paths symlink escape outside workspace_root fails closed.
    let outside = TempDir::new().unwrap();
    symlink(outside.path(), ws.join("escape_link")).unwrap();
    let mut spec_symlink = SandboxSpec::local(&ws);
    spec_symlink.kind = SandboxKind::Docker;
    spec_symlink.writable_paths.push(ws.join("escape_link"));
    assert!(matches!(
        build_docker_run_args(&spec_symlink, &DockerConfig::default(), "qioqio-sym-w"),
        Err(CoreError::SafetyViolation(_))
    ));

    // spec.writable_paths overlapping denied_paths fails closed.
    let mut spec_overlap = SandboxSpec::local(&ws);
    spec_overlap.kind = SandboxKind::Docker;
    spec_overlap.denied_paths = vec![ws.join("secrets")];
    spec_overlap.writable_paths = vec![ws.join("secrets/nested")];
    assert!(matches!(
        build_docker_run_args(&spec_overlap, &DockerConfig::default(), "qioqio-overlap"),
        Err(CoreError::SafetyViolation(_))
    ));

    // Normalized in-bounds writable subpath mounts cleanly without `..`.
    let mut spec_clean_sub = SandboxSpec::local(&ws);
    spec_clean_sub.kind = SandboxKind::Docker;
    spec_clean_sub.writable_paths = vec![ws.join("sub/../out")];
    let clean_args =
        build_docker_run_args(&spec_clean_sub, &DockerConfig::default(), "qioqio-clean-w").unwrap();
    let expected_mount = format!("{}:/workspace/out:rw", std::fs::canonicalize(ws.join("out")).unwrap().display());
    assert!(clean_args.contains(&expected_mount), "args: {:?}", clean_args);

    // Non-canonical denied_paths in build_docker_exec_args must still block container cwd = ".env".
    let ws_name = ws.file_name().unwrap().to_string_lossy().into_owned();
    let non_canonical_denied = ws.parent().unwrap().join("other").join("..").join(ws_name).join(".env");
    let handle = SandboxHandle {
        id: "id-noncanon".to_owned(),
        kind: SandboxKind::Docker,
        workspace_root: ws,
        work_dir: PathBuf::from("/workspace"),
        branch: None,
        container_id: Some("cid-noncanon".to_owned()),
        writable_paths: Vec::new(),
        denied_paths: vec![non_canonical_denied],
        network_allowed: false,
        metadata: BTreeMap::new(),
    };
    let mut denied_exec = ExecRequest::new("ls", vec![]);
    denied_exec.cwd = Some(PathBuf::from(".env"));
    assert!(matches!(
        build_docker_exec_args(&handle, &denied_exec, Path::new("/workspace")),
        Err(CoreError::SafetyViolation(_))
    ));
}

#[tokio::test]
async fn git_worktree_provider_blocks_remapped_denied_paths_and_supports_custom_base_and_refs_heads() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    std::fs::create_dir_all(repo.path().join("secrets")).unwrap();
    std::fs::write(repo.path().join("secrets/key.txt"), "topsecret\n").unwrap();
    git_cmd(repo.path(), &["add", "secrets/key.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "add secrets"]);
    git_cmd(repo.path(), &["branch", "release"]);

    let provider = GitWorktreeProvider::new()
        .with_worktree_base_dir(repo.path().join("agents_wt"));
    let mut spec = SandboxSpec::local(repo.path());
    spec.kind = SandboxKind::GitWorktree;
    spec.denied_paths = vec![
        repo.path().join("secrets"),
        repo.path().join("other/../nonexistent_secret"),
    ];

    let handle = provider.provision(&spec).await.unwrap();
    // Custom worktree_base_dir inside repo_root is excluded properly via .git/info/exclude.
    let exclude_content =
        std::fs::read_to_string(repo.path().join(".git/info/exclude")).unwrap();
    assert!(exclude_content.contains("agents_wt/"), "exclude: {exclude_content}");
    assert_eq!(git_cmd(repo.path(), &["status", "--porcelain"]), "");

    // Relative cwd inside remapped denied_paths fails with SafetyViolation.
    let mut denied_req = ExecRequest::new("pwd", vec![]);
    denied_req.cwd = Some(PathBuf::from("secrets"));
    assert!(matches!(
        provider.exec(&handle, denied_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    let mut noncanon_denied_req = ExecRequest::new("pwd", vec![]);
    noncanon_denied_req.cwd = Some(PathBuf::from("nonexistent_secret"));
    assert!(matches!(
        provider.exec(&handle, noncanon_denied_req).await,
        Err(CoreError::SafetyViolation(_))
    ));

    // Enqueue merge targeting "refs/heads/release" (non-checked-out with refs/heads/ prefix).
    std::fs::write(handle.work_dir.join("feature.txt"), "done\n").unwrap();
    git_cmd(&handle.work_dir, &["add", "feature.txt"]);
    git_cmd(&handle.work_dir, &["commit", "-m", "feature"]);
    let outcome = provider
        .enqueue_rebase_merge(&handle, "refs/heads/release")
        .await
        .unwrap();
    assert!(outcome.merged);
    assert_eq!(
        git_cmd(repo.path(), &["show", "release:feature.txt"]),
        "done"
    );

    // Enqueue merge targeting "refs/heads/main" (checked-out branch with refs/heads/ prefix).
    let outcome_main = provider
        .enqueue_rebase_merge(&handle, "refs/heads/main")
        .await
        .unwrap();
    assert!(outcome_main.merged);
    assert!(repo.path().join("feature.txt").exists());

    provider.teardown(&handle).await.unwrap();
}

#[tokio::test]
async fn local_provider_truncation_avoids_spurious_utf8_replacement_char() {
    let tmp = TempDir::new().unwrap();
    let provider = LocalProcessProvider::new();
    let handle = provider.provision(&SandboxSpec::local(tmp.path())).await.unwrap();

    // 4-byte emoji split at byte 10 -> "aaaaaaa" (7 bytes) without U+FFFD.
    let mut req_emoji = ExecRequest::new(
        "sh",
        vec!["-c".to_owned(), "printf 'aaaaaaa🦀🦀🦀'".to_owned()],
    );
    req_emoji.max_output_bytes = Some(10);
    let out_emoji = provider.exec(&handle, req_emoji).await.unwrap();
    assert!(out_emoji.truncated);
    assert_eq!(out_emoji.stdout, "aaaaaaa");
    assert!(!out_emoji.stdout.contains('\u{FFFD}'));

    // 3-byte CJK split at byte 10 -> "你好你" (9 bytes) without U+FFFD.
    let mut req_cjk = ExecRequest::new(
        "sh",
        vec!["-c".to_owned(), "printf '你好你好'".to_owned()],
    );
    req_cjk.max_output_bytes = Some(10);
    let out_cjk = provider.exec(&handle, req_cjk).await.unwrap();
    assert!(out_cjk.truncated);
    assert_eq!(out_cjk.stdout, "你好你");
    assert!(!out_cjk.stdout.contains('\u{FFFD}'));

    // Untruncated invalid UTF-8 byte in the stream still decodes lossily as U+FFFD.
    let mut req_invalid = ExecRequest::new(
        "sh",
        vec!["-c".to_owned(), "printf 'a\\377b'".to_owned()],
    );
    req_invalid.max_output_bytes = Some(64);
    let out_invalid = provider.exec(&handle, req_invalid).await.unwrap();
    assert!(!out_invalid.truncated);
    assert_eq!(out_invalid.stdout, "a\u{FFFD}b");
}

#[tokio::test]
async fn worktree_snapshot_provider_cross_instance_dirty_restore() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    std::fs::write(repo.path().join("tracked.txt"), "v1\n").unwrap();
    git_cmd(repo.path(), &["add", "tracked.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "v1"]);
    let v1_head = git_cmd(repo.path(), &["rev-parse", "HEAD"]);

    let local_provider = LocalProcessProvider::new();
    let handle = local_provider
        .provision(&SandboxSpec::local(repo.path()))
        .await
        .unwrap();

    std::fs::write(repo.path().join("tracked.txt"), "v1_dirty_cross\n").unwrap();
    std::fs::write(repo.path().join("untracked.txt"), "untracked_cross\n").unwrap();

    let snap_provider_1 = WorktreeSnapshotProvider::new();
    let dirty_snap = snap_provider_1
        .fork_snapshot(&handle, Some("cross-instance"))
        .await
        .unwrap();

    // Mutate workspace after snapshot.
    std::fs::write(repo.path().join("tracked.txt"), "corrupted\n").unwrap();
    std::fs::remove_file(repo.path().join("untracked.txt")).unwrap();
    std::fs::write(repo.path().join("noise.txt"), "junk\n").unwrap();

    // Restore using a brand-new provider instance (empty in-memory map).
    let snap_provider_2 = WorktreeSnapshotProvider::new();
    snap_provider_2
        .restore_snapshot(&handle, &dirty_snap.id)
        .await
        .unwrap();

    assert_eq!(git_cmd(repo.path(), &["rev-parse", "HEAD"]), v1_head);
    assert_eq!(
        std::fs::read_to_string(repo.path().join("tracked.txt")).unwrap(),
        "v1_dirty_cross\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("untracked.txt")).unwrap(),
        "untracked_cross\n"
    );
    assert!(!repo.path().join("noise.txt").exists());

    // Verify out-of-band base ref was created for dirty snapshot and cleaned up on discard.
    let base_ref = format!("refs/qioqio-snapshots-base/{}", dirty_snap.id.as_str());
    assert_eq!(git_cmd(repo.path(), &["rev-parse", "--verify", &base_ref]), v1_head);
    snap_provider_2
        .discard_snapshot(&handle, &dirty_snap.id)
        .await
        .unwrap();
    let check_after_discard = StdCommand::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["rev-parse", "--verify", &base_ref])
        .output()
        .unwrap();
    assert!(!check_after_discard.status.success());
}

#[test]
fn docker_provider_rejects_csv_quoted_mount_sources_and_container_cwd_symlinks() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let sub = ws.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(ws.join(".env"), "SECRET=1\n").unwrap();

    // Symlink inside workspace to denied .env, outside /etc, dangling outside, and valid in-bounds dir.
    symlink(ws.join(".env"), ws.join("env_alias")).unwrap();
    symlink("/etc", ws.join("etc_alias")).unwrap();
    symlink("/etc/nonexistent_qioqio_dir", ws.join("dangling_etc")).unwrap();
    symlink(&sub, ws.join("sub_link")).unwrap();

    // Symlinks and directories with commas in their path for CSV --mount tests.
    let link_var_run = tmp.path().join("var_run_alias");
    symlink("/var/run", &link_var_run).unwrap();

    let link_comma_var_run = tmp.path().join("dir,with,comma");
    symlink("/var/run", &link_comma_var_run).unwrap();

    let dir_comma_with_sock = tmp.path().join("sock,dir,comma");
    std::fs::create_dir_all(&dir_comma_with_sock).unwrap();
    std::fs::write(dir_comma_with_sock.join("docker.sock"), "").unwrap();

    let safe_comma_dir = tmp.path().join("safe,dir,comma");
    std::fs::create_dir_all(&safe_comma_dir).unwrap();

    let bad_mount_vectors: Vec<Vec<String>> = vec![
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,source=\"/var/run\",target=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount=type=bind,src=\"/var\",dst=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,src=\"/\",dst=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            format!("type=bind,src=\"{}\",dst=/s", link_var_run.display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,\"src=/var/run\",target=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,'src=/var/run',target=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,\"src\"=\"/var/run\",target=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,\tsource = \"/var/run\" ,\ttarget=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            format!("type=bind,src=\"{}\",dst=/s", link_comma_var_run.display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            format!("type=bind,src=\"{}\",dst=/s", dir_comma_with_sock.display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,src=\"/var/run".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "-v".into(),
            "\"/var/run\":/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--volume=\"/var/run:/s\"".into(),
            "alpine".into(),
        ],
    ];

    for args in &bad_mount_vectors {
        assert!(
            matches!(validate_docker_args(args), Err(CoreError::SafetyViolation(_))),
            "validate_docker_args should reject {:?}",
            args
        );

        let mut spec = SandboxSpec::local(&ws);
        spec.kind = SandboxKind::Docker;
        let cfg = DockerConfig {
            extra_args: args[1..args.len() - 1].to_vec(),
            ..DockerConfig::default()
        };
        assert!(
            matches!(
                build_docker_run_args(&spec, &cfg, "qioqio-quoted-mount"),
                Err(CoreError::SafetyViolation(_))
            ),
            "build_docker_run_args should reject extra_args for {:?}",
            args
        );
    }

    // Safe quoted --mount path with commas must be allowed.
    let ok_comma_args = vec![
        "run".to_owned(),
        "--mount".to_owned(),
        format!("type=bind,src=\"{}\",dst=/s", safe_comma_dir.display()),
        "alpine".to_owned(),
    ];
    validate_docker_args(&ok_comma_args).unwrap();

    // Absolute container cwd symlink resolution in build_docker_exec_args.
    let handle = SandboxHandle {
        id: "id-abs-cwd".to_owned(),
        kind: SandboxKind::Docker,
        workspace_root: ws.clone(),
        work_dir: PathBuf::from("/workspace"),
        branch: None,
        container_id: Some("cid-abs-cwd".to_owned()),
        writable_paths: vec![ws.clone()],
        denied_paths: vec![ws.join(".env")],
        network_allowed: false,
        metadata: BTreeMap::new(),
    };

    for bad_cwd in [
        PathBuf::from("/workspace/env_alias"),
        PathBuf::from("/workspace/etc_alias"),
        PathBuf::from("/workspace/dangling_etc/nested"),
        PathBuf::from("/workspace/etc_alias/.."),
        ws.join("etc_alias"),
    ] {
        let mut req = ExecRequest::new("ls", vec![]);
        req.cwd = Some(bad_cwd.clone());
        assert!(
            matches!(
                build_docker_exec_args(&handle, &req, Path::new("/workspace")),
                Err(CoreError::SafetyViolation(_))
            ),
            "expected SafetyViolation for cwd {:?}",
            bad_cwd
        );
    }

    // Valid absolute container cwds (workspace root, nonexistent subdir, in-bounds symlink) succeed.
    let mut ok_root = ExecRequest::new("pwd", vec![]);
    ok_root.cwd = Some(PathBuf::from("/workspace"));
    let root_args = build_docker_exec_args(&handle, &ok_root, Path::new("/workspace")).unwrap();
    assert!(root_args.contains(&"/workspace".to_owned()));

    let mut ok_nonexistent = ExecRequest::new("pwd", vec![]);
    ok_nonexistent.cwd = Some(PathBuf::from("/workspace/out"));
    let out_args =
        build_docker_exec_args(&handle, &ok_nonexistent, Path::new("/workspace")).unwrap();
    assert!(out_args.contains(&"/workspace/out".to_owned()));

    let mut ok_symlink = ExecRequest::new("pwd", vec![]);
    ok_symlink.cwd = Some(PathBuf::from("/workspace/sub_link"));
    let sym_args = build_docker_exec_args(&handle, &ok_symlink, Path::new("/workspace")).unwrap();
    assert!(sym_args.contains(&"/workspace/sub".to_owned()));
}

#[tokio::test]
async fn worktree_snapshot_provider_clean_commit_with_base_head_trailer_preserves_head_cross_instance()
{
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    let parent_sha = git_cmd(repo.path(), &["rev-parse", "HEAD"]);

    // User creates a normal clean commit whose message contains `qioqio-base-head: <parent_sha>`.
    std::fs::write(repo.path().join("feature.txt"), "user feature\n").unwrap();
    git_cmd(repo.path(), &["add", "feature.txt"]);
    let user_msg = format!("feat: add feature\n\nqioqio-base-head: {parent_sha}");
    git_cmd(repo.path(), &["commit", "-m", &user_msg]);
    let user_commit_sha = git_cmd(repo.path(), &["rev-parse", "HEAD"]);
    assert_ne!(user_commit_sha, parent_sha);

    let local_provider = LocalProcessProvider::new();
    let handle = local_provider
        .provision(&SandboxSpec::local(repo.path()))
        .await
        .unwrap();

    let snap_provider_1 = WorktreeSnapshotProvider::new();
    let clean_snap = snap_provider_1
        .fork_snapshot(&handle, Some("clean-user-trailer"))
        .await
        .unwrap();

    // Clean snapshot must NOT create an out-of-band base ref.
    let base_ref = format!("refs/qioqio-snapshots-base/{}", clean_snap.id.as_str());
    let base_ref_check = StdCommand::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["rev-parse", "--verify", &base_ref])
        .output()
        .unwrap();
    assert!(!base_ref_check.status.success());

    // Mutate repo after snapshot (both a new commit and an untracked file).
    std::fs::write(repo.path().join("later.txt"), "later\n").unwrap();
    git_cmd(repo.path(), &["add", "later.txt"]);
    git_cmd(repo.path(), &["commit", "-m", "later commit"]);
    std::fs::write(repo.path().join("untracked_junk.txt"), "junk\n").unwrap();

    // Restore from a fresh provider instance: HEAD must remain at user_commit_sha with clean status.
    let snap_provider_2 = WorktreeSnapshotProvider::new();
    snap_provider_2
        .restore_snapshot(&handle, &clean_snap.id)
        .await
        .unwrap();

    assert_eq!(git_cmd(repo.path(), &["rev-parse", "HEAD"]), user_commit_sha);
    assert_eq!(git_cmd(repo.path(), &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("feature.txt")).unwrap(),
        "user feature\n"
    );
    assert!(!repo.path().join("later.txt").exists());
    assert!(!repo.path().join("untracked_junk.txt").exists());
}

#[tokio::test]
async fn symlink_dotdot_nonexistent_segment_confinement_across_local_worktree_and_docker() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    let sub = ws.join("sub");
    let out = ws.join("out");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(ws.join(".env"), "SECRET=1\n").unwrap();

    // Symlinks: outside escape, denied .env alias, /etc alias, dangling /etc alias, and relative escape.
    symlink(&outside, ws.join("escape_link")).unwrap();
    symlink(ws.join(".env"), ws.join("env_alias")).unwrap();
    symlink("/etc", ws.join("etc_alias")).unwrap();
    symlink("/etc/nonexistent_qioqio_dir", ws.join("dangling_etc")).unwrap();
    symlink("../outside", ws.join("rel_escape_link")).unwrap();

    // 1. LocalProcessProvider::exec vectors.
    let local = LocalProcessProvider::new();
    let mut local_spec = SandboxSpec::local(&ws);
    local_spec.denied_paths = vec![ws.join(".env")];
    let local_handle = local.provision(&local_spec).await.unwrap();

    for bad_cwd in [
        PathBuf::from("nonexistent/../escape_link"),
        PathBuf::from("nonexistent/../rel_escape_link"),
        PathBuf::from("nonexistent/../nonexistent2/../escape_link"),
        PathBuf::from("nonexistent/../env_alias"),
        PathBuf::from("etc_alias/nonexistent/.."),
        ws.join("etc_alias/nonexistent/.."),
        ws.join("etc_alias/.."),
        PathBuf::from("env_alias/nonexistent/.."),
        PathBuf::from("dangling_etc/sub/.."),
    ] {
        let mut req = ExecRequest::new("pwd", vec![]);
        req.cwd = Some(bad_cwd.clone());
        assert!(
            matches!(
                local.exec(&local_handle, req).await,
                Err(CoreError::SafetyViolation(_))
            ),
            "LocalProcessProvider::exec should reject {:?} with SafetyViolation",
            bad_cwd
        );
    }

    // Valid `sub/../out` (existing `sub`) and `nonexistent_sub/../out` (non-existent `sub`) still succeed.
    for ok_cwd in [PathBuf::from("sub/../out"), PathBuf::from("nonexistent_sub/../out")] {
        let mut req = ExecRequest::new("pwd", vec![]);
        req.cwd = Some(ok_cwd.clone());
        let output = local.exec(&local_handle, req).await.unwrap();
        assert_eq!(output.exit_code, 0);
        assert_eq!(
            PathBuf::from(output.stdout.trim()),
            std::fs::canonicalize(&out).unwrap(),
            "expected {:?} to resolve to out",
            ok_cwd
        );
    }

    // 2. GitWorktreeProvider::exec vectors.
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let wt_provider = GitWorktreeProvider::new();
    let mut wt_spec = SandboxSpec::local(&repo);
    wt_spec.kind = SandboxKind::GitWorktree;
    let wt_handle = wt_provider.provision(&wt_spec).await.unwrap();
    symlink(&outside, wt_handle.work_dir.join("escape_link")).unwrap();
    symlink("/etc", wt_handle.work_dir.join("etc_alias")).unwrap();

    for bad_cwd in [
        PathBuf::from("nonexistent/../escape_link"),
        PathBuf::from("etc_alias/nonexistent/.."),
    ] {
        let mut req = ExecRequest::new("pwd", vec![]);
        req.cwd = Some(bad_cwd.clone());
        assert!(
            matches!(
                wt_provider.exec(&wt_handle, req).await,
                Err(CoreError::SafetyViolation(_))
            ),
            "GitWorktreeProvider::exec should reject {:?} with SafetyViolation",
            bad_cwd
        );
    }
    wt_provider.teardown(&wt_handle).await.unwrap();

    // 3. DockerProvider::build_docker_exec_args vectors.
    let docker_handle = SandboxHandle {
        id: "id-dotdot".to_owned(),
        kind: SandboxKind::Docker,
        workspace_root: ws.clone(),
        work_dir: PathBuf::from("/workspace"),
        branch: None,
        container_id: Some("cid-dotdot".to_owned()),
        writable_paths: vec![ws.clone()],
        denied_paths: vec![ws.join(".env")],
        network_allowed: false,
        metadata: BTreeMap::new(),
    };

    for bad_cwd in [
        PathBuf::from("/workspace/nonexistent/../env_alias"),
        PathBuf::from("/workspace/nonexistent/../escape_link"),
        PathBuf::from("nonexistent/../env_alias"),
        PathBuf::from("nonexistent/../escape_link"),
        PathBuf::from("/workspace/etc_alias/nonexistent/.."),
        PathBuf::from("etc_alias/nonexistent/.."),
        PathBuf::from("/workspace/env_alias/nonexistent/.."),
        PathBuf::from("/workspace/dangling_etc/sub/.."),
        ws.join("etc_alias/nonexistent/.."),
        ws.join("etc_alias/.."),
    ] {
        let mut req = ExecRequest::new("pwd", vec![]);
        req.cwd = Some(bad_cwd.clone());
        assert!(
            matches!(
                build_docker_exec_args(&docker_handle, &req, Path::new("/workspace")),
                Err(CoreError::SafetyViolation(_))
            ),
            "build_docker_exec_args should reject {:?} with SafetyViolation",
            bad_cwd
        );
    }

    // Valid container `sub/../out` and `nonexistent_sub/../out` still resolve to `/workspace/out`.
    for ok_cwd in [
        PathBuf::from("/workspace/sub/../out"),
        PathBuf::from("/workspace/nonexistent_sub/../out"),
    ] {
        let mut req = ExecRequest::new("pwd", vec![]);
        req.cwd = Some(ok_cwd.clone());
        let args = build_docker_exec_args(&docker_handle, &req, Path::new("/workspace")).unwrap();
        assert!(args.contains(&"/workspace/out".to_owned()), "args: {:?}", args);
    }

    // 4. DockerProvider::build_docker_run_args writable_paths vectors.
    for bad_writable in [
        ws.join("nonexistent/../escape_link"),
        ws.join("etc_alias/nonexistent/.."),
        ws.join("nonexistent/../env_alias"),
        ws.join("dangling_etc/sub/.."),
    ] {
        let mut spec = SandboxSpec::local(&ws);
        spec.kind = SandboxKind::Docker;
        spec.denied_paths = vec![ws.join(".env")];
        spec.writable_paths = vec![bad_writable.clone()];
        assert!(
            matches!(
                build_docker_run_args(&spec, &DockerConfig::default(), "qioqio-dotdot-w"),
                Err(CoreError::SafetyViolation(_))
            ),
            "build_docker_run_args should reject writable_path {:?}",
            bad_writable
        );
    }

    // Valid writable_path `nonexistent_sub/../out` mounts `/workspace/out:rw`.
    let mut ok_w_spec = SandboxSpec::local(&ws);
    ok_w_spec.kind = SandboxKind::Docker;
    ok_w_spec.writable_paths = vec![ws.join("nonexistent_sub/../out")];
    let ok_w_args =
        build_docker_run_args(&ok_w_spec, &DockerConfig::default(), "qioqio-ok-w").unwrap();
    let expected_out_mount = format!(
        "{}:/workspace/out:rw",
        std::fs::canonicalize(&out).unwrap().display()
    );
    assert!(ok_w_args.contains(&expected_out_mount), "args: {:?}", ok_w_args);
}

#[test]
fn docker_provider_rejects_var_alias_dotdot_and_double_empty_quoted_mount_src() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let var_alias = tmp.path().join("var_alias");
    symlink("/var", &var_alias).unwrap();

    let sock_dir = tmp.path().join("sock_dir");
    std::fs::create_dir_all(&sock_dir).unwrap();
    let real_sock = sock_dir.join("docker.sock");
    std::fs::write(&real_sock, "").unwrap();
    let sock_alias = tmp.path().join("innocent_alias");
    symlink(&real_sock, &sock_alias).unwrap();

    let loop_a = tmp.path().join("loop_a");
    let loop_b = tmp.path().join("loop_b");
    symlink(&loop_b, &loop_a).unwrap();
    symlink(&loop_a, &loop_b).unwrap();

    let bad_vectors: Vec<Vec<String>> = vec![
        vec![
            "run".into(),
            "-v".into(),
            format!("{}/nonexistent/..:/s", var_alias.display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "-v".into(),
            format!("{}/nonexistent/../var_alias:/s", tmp.path().display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            format!("type=bind,src=\"{}/nonexistent/..\",dst=/s", var_alias.display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,src=\"\"/var/run\"\",dst=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "--mount".into(),
            "type=bind,src=''/var/run'',dst=/s".into(),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "-v".into(),
            format!("{}/nonexistent/..:/s", sock_alias.display()),
            "alpine".into(),
        ],
        vec![
            "run".into(),
            "-v".into(),
            format!("{}:/s", loop_a.display()),
            "alpine".into(),
        ],
    ];

    for args in &bad_vectors {
        assert!(
            matches!(validate_docker_args(args), Err(CoreError::SafetyViolation(_))),
            "validate_docker_args should reject {:?}",
            args
        );

        let mut spec = SandboxSpec::local(&ws);
        spec.kind = SandboxKind::Docker;
        let cfg = DockerConfig {
            extra_args: args[1..args.len() - 1].to_vec(),
            ..DockerConfig::default()
        };
        assert!(
            matches!(
                build_docker_run_args(&spec, &cfg, "qioqio-rechallenge"),
                Err(CoreError::SafetyViolation(_))
            ),
            "build_docker_run_args should reject extra_args for {:?}",
            args
        );
    }
}

#[tokio::test]
async fn git_worktree_provider_remaps_subpath_writable_paths_and_rejects_escapes() {
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());

    let provider = GitWorktreeProvider::new();

    // 1. Subpath writable_paths=["reports"] with read_only_rootfs=true remaps into work_dir/reports
    let mut spec = SandboxSpec::local(repo.path());
    spec.kind = SandboxKind::GitWorktree;
    spec.read_only_rootfs = true;
    spec.writable_paths = vec![PathBuf::from("reports")];

    let handle = provider.provision(&spec).await.unwrap();
    assert_eq!(
        handle.metadata.get("qioqio.read_only_rootfs"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(handle.writable_paths, vec![handle.work_dir.join("reports")]);
    provider.teardown(&handle).await.unwrap();

    // 2. Empty writable_paths with read_only_rootfs=true preserves empty writable_paths
    let mut ro_spec = SandboxSpec::local(repo.path());
    ro_spec.kind = SandboxKind::GitWorktree;
    ro_spec.read_only_rootfs = true;
    ro_spec.writable_paths = Vec::new();
    let ro_handle = provider.provision(&ro_spec).await.unwrap();
    assert_eq!(
        ro_handle.metadata.get("qioqio.read_only_rootfs"),
        Some(&serde_json::json!(true))
    );
    assert!(ro_handle.writable_paths.is_empty());
    provider.teardown(&ro_handle).await.unwrap();

    // 3. `..` escape in writable_paths fails closed without leaking worktrees
    let mut esc_spec = SandboxSpec::local(repo.path());
    esc_spec.kind = SandboxKind::GitWorktree;
    esc_spec.writable_paths = vec![PathBuf::from("../outside")];
    let err = provider.provision(&esc_spec).await.unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));
    assert_eq!(git_cmd(repo.path(), &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count(), 1);
}

#[tokio::test]
async fn git_worktree_enqueue_rebase_merge_handles_detached_head_clean_dirty_and_cas() {
    // 1. Clean detached HEAD with target_branch="HEAD" rebases and fast-forwards detached HEAD
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());
    git_cmd(repo.path(), &["checkout", "--detach", "HEAD"]);

    let provider = GitWorktreeProvider::new();
    let mut spec = SandboxSpec::local(repo.path());
    spec.kind = SandboxKind::GitWorktree;
    let handle = provider.provision(&spec).await.unwrap();

    std::fs::write(handle.work_dir.join("detached_ok.txt"), "hello detached\n").unwrap();
    git_cmd(&handle.work_dir, &["add", "detached_ok.txt"]);
    git_cmd(&handle.work_dir, &["commit", "-m", "detached worktree commit"]);

    let outcome = provider.enqueue_rebase_merge(&handle, "HEAD").await.unwrap();
    assert!(outcome.merged);
    assert_eq!(outcome.target_branch, "HEAD");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("detached_ok.txt")).unwrap(),
        "hello detached\n"
    );
    provider.teardown(&handle).await.unwrap();
    assert_eq!(
        git_cmd(repo.path(), &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count(),
        1
    );

    // 2. Dirty detached HEAD fails with Conflict without mutating workspace_root
    std::fs::write(repo.path().join("README.md"), "dirty detached\n").unwrap();
    let handle2 = provider.provision(&spec).await.unwrap();
    std::fs::write(handle2.work_dir.join("other.txt"), "x\n").unwrap();
    git_cmd(&handle2.work_dir, &["add", "other.txt"]);
    git_cmd(&handle2.work_dir, &["commit", "-m", "other commit"]);

    let err = provider
        .enqueue_rebase_merge(&handle2, "HEAD")
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)), "got {err:?}");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("README.md")).unwrap(),
        "dirty detached\n"
    );
    provider.teardown(&handle2).await.unwrap();
}
