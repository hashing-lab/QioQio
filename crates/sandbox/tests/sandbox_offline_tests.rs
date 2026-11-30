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

#[path = "sandbox_offline_tests/part_a.rs"]
mod part_a;
#[path = "sandbox_offline_tests/part_b.rs"]
mod part_b;
#[path = "sandbox_offline_tests/part_c.rs"]
mod part_c;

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
