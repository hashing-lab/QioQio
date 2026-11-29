use super::*;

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
