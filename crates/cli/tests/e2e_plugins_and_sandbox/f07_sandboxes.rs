use super::*;


// ============================================================================
// F07: 3-Layer Sandbox & M06 Worktree/Docker Isolation (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f07_local_sandbox_executes_within_workdir() {
    let dir = TestDir::new("f07_local");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"local.txt","content":"local"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "local", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(dir.read_file("local.txt"), "local");
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f07_git_worktree_sandbox_isolates_and_merges_cleanly() {
    let dir = TestDir::new("f07_worktree");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/wt.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "edit", vec![tool_call("c1", "write", json!({"path":"wt_file.txt","content":"from worktree\n"}))])
        .push_text("worker", "merged")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "wt edit", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(dir.exists("wt_file.txt"));
}

#[test]
fn t1_f07_docker_sandbox_profile_validates_without_docker_sock() {
    let dir = TestDir::new("f07_docker_cfg");
    let overlay = write_overlay_toml(
        &dir,
        "docker.toml",
        r#"
[sandbox]
kind = "docker"
docker_image = "rust:1.99-slim"
forbid_docker_sock = true
read_only_rootfs = true
cpu_limit = 2.0
memory_limit_mb = 1024
"#,
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .arg("--json")
        .run_json();
    assert!(val.get("executors").is_some() || val.get("sandbox").is_some());
}

#[test]
fn t1_f07_sandbox_env_allowlist_strips_sensitive_host_env() {
    let dir = TestDir::new("f07_env_strip");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "env",
            vec![tool_call(
                "c1",
                "bash_pty",
                json!({"command":"sh -c 'if [ -z \"${SECRET_HOST_VAR:-}\" ]; then echo STRIPPED; else echo \"$SECRET_HOST_VAR\"; fi'"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .env("SECRET_HOST_VAR", "SUPER_SECRET_VALUE_999")
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "env check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("STRIPPED"))
        }),
        "expected STRIPPED confirmation in bash_pty tool_result"
    );
    assert!(!events.iter().any(|e| e.to_string().contains("SUPER_SECRET_VALUE_999")));
}

#[test]
fn t1_f07_git_worktree_snapshot_rollback_on_failure() {
    let dir = TestDir::new("f07_wt_rollback");
    let sess_dir = dir.mkdir(".qioqio/session");
    dir.write_file("README.md", "# clean baseline\n");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/wt_fail.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true

[plugins]
max_stop_retries = 1

[plugins.config.m07_deterministic_verifier]
max_stop_retries = 1
stop_verify_commands = ["false"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "edit", vec![tool_call("c1", "write", json!({"path":"unverified.txt","content":"dirty"}))])
        .push_text("worker", "attempt1")
        .push_text("worker", "attempt2")
        .write_to(&dir, ".qioqio/m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail merge", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    assert!(!dir.exists("unverified.txt"), "failed worktree must not auto-merge into main repo");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed verification_result event in events.jsonl"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.get("verified").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out, "failed worktree verification must report error diagnostic");
    }
}

#[test]
fn t2_f07_docker_sock_mount_strictly_forbidden() {
    let dir = TestDir::new("f07_forbid_sock");
    let overlay = write_overlay_toml(
        &dir,
        "sock.toml",
        r#"
[sandbox]
kind = "docker"
docker_image = "alpine:latest"
forbid_docker_sock = false
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sock", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "forbid_docker_sock=false must be rejected");
}

#[test]
fn t2_f07_docker_sock_in_writable_paths_forbidden() {
    let dir = TestDir::new("f07_sock_path");
    let overlay = write_overlay_toml(
        &dir,
        "sock_path.toml",
        r#"
[sandbox]
writable_paths = ["/var/run/docker.sock"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sock path", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "docker.sock in writable_paths must be rejected");
}

#[test]
fn t2_f07_docker_empty_image_rejected() {
    let dir = TestDir::new("f07_empty_img");
    let overlay = write_overlay_toml(
        &dir,
        "empty_img.toml",
        r#"
[sandbox]
kind = "docker"
docker_image = ""
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "img", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "empty docker_image must be rejected");
}

#[test]
fn t2_f07_git_worktree_on_non_git_dir_fails_closed() {
    let dir = TestDir::new("f07_no_git");
    let overlay = write_overlay_toml(
        &dir,
        "wt_nongit.toml",
        r#"
[sandbox]
kind = "git_worktree"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "wt", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "git_worktree on non-git workspace must fail closed");
}

#[test]
fn t2_f07_zero_memory_limit_fails_validation() {
    let dir = TestDir::new("f07_zero_mem");
    let overlay = write_overlay_toml(
        &dir,
        "zero_mem.toml",
        r#"
[sandbox]
memory_limit_mb = 0
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "mem", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "memory_limit_mb=0 must fail validation");
}
