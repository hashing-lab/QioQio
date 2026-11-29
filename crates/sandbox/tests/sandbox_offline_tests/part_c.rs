use super::*;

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
