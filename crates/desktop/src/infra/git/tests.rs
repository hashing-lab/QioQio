use super::*;

#[test]
fn inspects_real_git_repo_modified_and_untracked_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@qioqio.local"]);
    run(&["config", "user.name", "QioQio Test"]);

    std::fs::write(dir.path().join("lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n")
        .unwrap();
    run(&["add", "lib.rs"]);
    run(&["commit", "-m", "init"]);

    // Modify tracked file + create untracked file
    std::fs::write(
        dir.path().join("lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a.saturating_add(b)\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.md"), "# Notes\nHello\n").unwrap();

    let snap = inspect_workspace_git(dir.path());
    assert!(snap.is_git_repo);
    assert_eq!(snap.branch, "main");
    assert_eq!(snap.files.len(), 2);

    let lib = snap.files.iter().find(|f| f.path == "lib.rs").expect("lib.rs diff");
    assert_eq!(lib.status, FileChangeStatus::Modified);
    assert_eq!(lib.language, "rust");
    assert_eq!(lib.added, 1);
    assert_eq!(lib.removed, 1);
    assert!(!lib.hunks.is_empty());

    let notes = snap.files.iter().find(|f| f.path == "notes.md").expect("notes.md untracked");
    assert_eq!(notes.status, FileChangeStatus::Added);
    assert_eq!(notes.added, 2);
    assert_eq!(snap.total_added, 3);
    assert_eq!(snap.total_removed, 1);

    // Stage lib.rs, verify staged flag in snapshot, unstage, then commit all
    git_stage_file(dir.path(), "lib.rs", true).expect("stage lib.rs");
    let snap_staged = inspect_workspace_git(dir.path());
    assert!(snap_staged.files.iter().find(|f| f.path == "lib.rs").unwrap().staged);
    git_stage_file(dir.path(), "lib.rs", false).expect("unstage lib.rs");
    let snap_unstaged = inspect_workspace_git(dir.path());
    assert!(!snap_unstaged.files.iter().find(|f| f.path == "lib.rs").unwrap().staged);

    let sha = git_commit_staged(dir.path(), "feat: saturate add and add notes", true)
        .expect("commit");
    assert!(!sha.is_empty());
    let snap_clean = inspect_workspace_git(dir.path());
    assert!(snap_clean.files.is_empty(), "repo should be clean after commit");
}

#[test]
fn lists_workspace_files_switches_branches_and_stages_single_hunk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@qioqio.local"]);
    run(&["config", "user.name", "QioQio Test"]);

    // Create a 20-line file so edits at top and bottom produce 2 separate hunks
    let mut lines: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
    std::fs::write(dir.path().join("multi.txt"), lines.join("\n") + "\n").unwrap();
    run(&["add", "multi.txt"]);
    run(&["commit", "-m", "init multi"]);

    // Workspace file listing
    let files = list_workspace_files(dir.path(), 50);
    assert!(files.iter().any(|f| f == "multi.txt"));

    // Branch creation & checkout
    run(&["branch", "feature/phase2"]);
    let branches = git_list_branches(dir.path());
    assert!(branches.contains(&"main".to_string()));
    assert!(branches.contains(&"feature/phase2".to_string()));
    git_checkout_branch(dir.path(), "feature/phase2").expect("checkout feature/phase2");
    assert_eq!(detect_git_branch(dir.path()).as_deref(), Some("feature/phase2"));

    // Edit line 1 and line 20 -> 2 distinct hunks
    lines[0] = "line 1 CHANGED".to_string();
    lines[19] = "line 20 CHANGED".to_string();
    std::fs::write(dir.path().join("multi.txt"), lines.join("\n") + "\n").unwrap();

    let snap = inspect_workspace_git(dir.path());
    let file = snap.files.iter().find(|f| f.path == "multi.txt").unwrap();
    assert_eq!(file.hunks.len(), 2, "expected 2 hunks in multi.txt");

    // Stage ONLY hunk #0 via git_stage_hunk
    git_stage_hunk(dir.path(), "multi.txt", &file.hunks[0], false).expect("stage hunk 0");
    let cached = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["diff", "--cached"])
        .output()
        .expect("git diff --cached");
    let cached_txt = String::from_utf8_lossy(&cached.stdout);
    assert!(cached_txt.contains("line 1 CHANGED"));
    assert!(!cached_txt.contains("line 20 CHANGED"));

    // Unstage hunk #0
    git_stage_hunk(dir.path(), "multi.txt", &file.hunks[0], true).expect("unstage hunk 0");
    let cached_after = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["diff", "--cached"])
        .output()
        .expect("git diff --cached");
    assert!(String::from_utf8_lossy(&cached_after.stdout).trim().is_empty());
}

#[test]
fn normalizes_clone_targets_and_builds_compare_pr_urls() {
    let (url, dir) = normalize_clone_target("hashing-lab/QioQio").expect("slug");
    assert_eq!(url, "https://github.com/hashing-lab/QioQio.git");
    assert_eq!(dir, "QioQio");

    let (ssh_url, ssh_dir) =
        normalize_clone_target("git@github.com:Jayl1n/zcode-acp.git").expect("ssh");
    assert_eq!(ssh_url, "git@github.com:Jayl1n/zcode-acp.git");
    assert_eq!(ssh_dir, "zcode-acp");

    let compare = build_compare_pr_url(
        "git@github.com:hashing-lab/QioQio.git",
        "feat/v08",
        "Release v0.8",
    )
    .expect("compare url");
    assert_eq!(
        compare,
        "https://github.com/hashing-lab/QioQio/compare/feat/v08?expand=1&title=Release+v0.8"
    );
}

#[test]
fn creates_merges_and_removes_real_git_worktree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let run = |cwd: &Path, args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&repo, &["init", "-b", "main"]);
    run(&repo, &["config", "user.email", "test@qioqio.local"]);
    run(&repo, &["config", "user.name", "QioQio Test"]);
    std::fs::write(repo.join("README.md"), "# Base\n").unwrap();
    run(&repo, &["add", "README.md"]);
    run(&repo, &["commit", "-m", "initial"]);

    let wt_path = dir.path().join("wt-feature");
    let created = git_worktree_add(&repo, "qioqio/wt-test", &wt_path).expect("worktree add");
    assert_eq!(created, wt_path);
    assert_eq!(detect_git_branch(&wt_path).as_deref(), Some("qioqio/wt-test"));

    // Make a commit inside the isolated worktree
    std::fs::write(wt_path.join("worktree.txt"), "isolated change\n").unwrap();
    run(&wt_path, &["add", "worktree.txt"]);
    run(&wt_path, &["commit", "-m", "feat: worktree commit"]);

    // Merge back into main and remove worktree
    let merged = git_worktree_merge_into_base(&repo, "qioqio/wt-test").expect("merge");
    assert!(merged.contains("qioqio/wt-test"));
    assert!(repo.join("worktree.txt").is_file());

    git_worktree_remove(&repo, &wt_path).expect("worktree remove");
    assert!(!wt_path.exists());
}

#[test]
fn creates_and_restores_non_destructive_git_checkpoint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    let run = |args: &[&str]| {
        let st = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git");
        assert!(st.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@qioqio.local"]);
    run(&["config", "user.name", "QioQio Test"]);
    std::fs::write(repo.join("notes.txt"), "v1\n").unwrap();
    run(&["add", "notes.txt"]);
    run(&["commit", "-m", "init"]);

    std::fs::write(repo.join("notes.txt"), "v2-checkpoint\n").unwrap();
    let cp = git_create_checkpoint(repo).expect("create checkpoint");
    assert_eq!(cp.files_changed, 1);
    assert!(!cp.git_ref.is_empty());

    std::fs::write(repo.join("notes.txt"), "v3-later\n").unwrap();
    let backup = git_restore_checkpoint(repo, &cp.git_ref).expect("restore checkpoint");
    assert!(backup.is_some());
    assert_eq!(
        std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
        "v2-checkpoint\n"
    );
}

#[test]
fn initializes_new_git_project_and_lists_recent_commits() {
    let base = tempfile::tempdir().expect("tempdir");
    let created = git_init_new_project(base.path(), "Demo App!").expect("init");
    assert!(created.ends_with("demo-app"));
    assert!(created.join("README.md").is_file());
    assert_eq!(detect_git_branch(&created).as_deref(), Some("main"));

    for args in [
        &["config", "user.email", "test@qioqio.local"][..],
        &["config", "user.name", "QioQio Test"],
        &["add", "README.md"],
        &["commit", "-m", "chore: initial readme"],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&created)
                .args(args)
                .status()
                .expect("git")
                .success()
        );
    }
    let commits = git_recent_commits(&created, 5);
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].1, "chore: initial readme");
}

#[test]
fn parses_worktree_porcelain_and_computes_canonical_paths() {
    let porcelain = "\
worktree /repo/qioqio-harness
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /home/user/.qioqio/worktrees/qioqio-harness/feat-switcher
HEAD 2222222222222222222222222222222222222222
branch refs/heads/feat/switcher
locked by user

worktree /home/user/.qioqio/worktrees/qioqio-harness/detached-wt
HEAD 3333333333333333333333333333333333333333
detached
prunable gitdir file points to non-existent location
";
    let entries = parse_worktree_list_porcelain(porcelain);
    assert_eq!(entries.len(), 3);
    assert!(entries[0].is_main);
    assert_eq!(entries[0].branch.as_deref(), Some("main"));
    assert!(!entries[0].is_detached);

    assert!(!entries[1].is_main);
    assert_eq!(entries[1].branch.as_deref(), Some("feat/switcher"));
    assert!(entries[1].is_locked);
    assert!(!entries[1].prunable);

    assert!(!entries[2].is_main);
    assert_eq!(entries[2].branch, None);
    assert!(entries[2].is_detached);
    assert!(entries[2].prunable);

    let root = Path::new("/tmp/qioqio-wt-root");
    let repo = Path::new("/data/git/qioqio-harness");
    let canonical = compute_canonical_worktree_path(root, repo, "qioqio/feat/my branch!");
    assert_eq!(
        canonical,
        PathBuf::from("/tmp/qioqio-wt-root/qioqio-harness/qioqio-feat-my-branch")
    );
}

#[test]
fn validates_branch_names_creates_branch_and_lists_real_worktrees() {
    assert!(validate_git_branch_name("feat/worktree-switcher").is_ok());
    assert!(validate_git_branch_name("").is_err());
    assert!(validate_git_branch_name("-bad").is_err());
    assert!(validate_git_branch_name("bad name").is_err());
    assert!(validate_git_branch_name("bad..ref").is_err());
    assert!(validate_git_branch_name("bad.lock").is_err());

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("demo-repo");
    let wt_root = dir.path().join("wt-root");
    std::fs::create_dir_all(&repo).unwrap();
    let run = |args: &[&str]| {
        let st = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .expect("git");
        assert!(st.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@qioqio.local"]);
    run(&["config", "user.name", "QioQio Test"]);
    std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "init"]);

    // Create & checkout a new branch directly
    git_create_and_checkout_branch(&repo, "feat/quick-branch").expect("checkout -b");
    assert_eq!(
        detect_git_branch(&repo).as_deref(),
        Some("feat/quick-branch")
    );
    git_checkout_branch(&repo, "main").expect("back to main");

    // Add an external worktree under wt_root (outside repo)
    let wt_path = compute_canonical_worktree_path(&wt_root, &repo, "qioqio/wt-1");
    git_worktree_add(&repo, "qioqio/wt-1", &wt_path).expect("worktree add");
    assert!(wt_path.is_dir());
    assert!(!wt_path.starts_with(&repo), "worktree must live outside repo");

    // Discover worktrees from both main repo and linked worktree
    let list_from_main = git_list_worktrees(&repo);
    assert_eq!(list_from_main.len(), 2);
    assert!(list_from_main[0].is_main);
    assert_eq!(list_from_main[0].branch.as_deref(), Some("main"));
    assert!(!list_from_main[1].is_main);
    assert_eq!(list_from_main[1].branch.as_deref(), Some("qioqio/wt-1"));
    assert!(paths_refer_to_same_dir(&list_from_main[1].path, &wt_path));

    let main_from_wt = git_main_worktree_root(&wt_path).expect("main root from wt");
    assert!(paths_refer_to_same_dir(&main_from_wt, &repo));

    // Remove and verify clean list
    git_worktree_remove(&repo, &wt_path).expect("remove wt");
    assert_eq!(git_list_worktrees(&repo).len(), 1);
}
