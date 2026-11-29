use super::*;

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
