use super::*;


#[test]
fn final_reg_r2_read_only_external_audit_allow_and_fail_closed_blocks() {
    let mock_acp = mock_acp_agent_path();

    // 1. Allow: code-audit (local, writable_paths = []) + explicit approve_safe_only (both without and with m06_sandbox_isolation)
    for m06 in [false, true] {
        let dir = TestDir::new(&format!("r2_ro_allow_m06_{m06}"));
        dir.write_file("src/lib.rs", "pub fn audit_me() {}\n");
        let sess_dir = dir.mkdir("session");
        let m06_line = if m06 {
            r#"
[plugins]
enabled = ["m01_exact_search", "m04_state_blackboard", "m06_sandbox_isolation", "m07_deterministic_verifier", "m10_safety_guard"]
"#
        } else {
            ""
        };
        let overlay = write_overlay_toml(
            &dir,
            "ro_allow.toml",
            &format!(
                r#"
{m06_line}
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = r#"[perm_id:audit-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "allow-once");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            !events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
            }),
            "read-only audit ACP role must not emit HookDecision block"
        );
    }

    // 2. Allow via template inheritance: acp_template sets deny_all, role inherits it under code-audit
    {
        let dir = TestDir::new("r2_ro_tpl_deny_all");
        dir.write_file("src/lib.rs", "pub fn audit_me() {}\n");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "ro_tpl.toml",
            &format!(
                r#"
[acp_templates.ro_audit_tpl]
adapter_name = "mock-acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
acp_permission_policy = "deny_all"

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_template = "ro_audit_tpl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = r#"[perm_id:tpl-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "reject-once");
    }

    // 2b. Allow in GitWorktree with writable_paths = [], read_only_rootfs = true, explicit approve_safe_only
    {
        let dir = TestDir::new("r2_ro_git_worktree");
        dir.write_file("src/lib.rs", "pub fn audit_wt() {}\n");
        dir.init_git_repo();
        let sess_dir = dir.mkdir(".qioqio/session");
        let overlay = write_overlay_toml(
            &dir,
            ".qioqio/ro_wt.toml",
            &format!(
                r#"
[sandbox]
kind = "git_worktree"
read_only_rootfs = true
writable_paths = []
worktree_auto_merge = false

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = r#"[perm_id:wt-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "allow-once");
    }

    // 3. Fail-Closed blocks: write policy, delegate_hitl, partial writable_paths, docker, and hybrid reviewer bypass
    let blocked_cases = [
        (
            "r2_block_bb_ws",
            "code-audit",
            format!(
                r#"
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        ),
        (
            "r2_block_hitl",
            "code-audit",
            format!(
                r#"
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        ),
        (
            "r2_block_partial_writable",
            "code-audit",
            format!(
                r#"
[sandbox]
writable_paths = ["reports"]

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        ),
        (
            "r2_block_docker_deny_all",
            "software-dev",
            format!(
                r#"
[sandbox]
kind = "docker"
docker_image = "alpine:3.20"
writable_paths = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "deny_all"
"#,
                mock_acp.display()
            ),
        ),
    ];

    for (label, profile_name, overlay_toml) in blocked_cases {
        let dir = TestDir::new(label);
        dir.mkdir("reports");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(&dir, "blocked.toml", &overlay_toml);
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", profile_name, "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "should block", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run();
        assert_failure_diagnostic(&out, label);
        assert!(!dir.exists("mock_acp_output.txt"), "{label} must not run ACP");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
            }),
            "{label} must record HookDecision block"
        );
    }

    // 4. Hybrid orchestrator_worker: worker is read-only audit ACP (allowed), reviewer is ACP approve_blackboard_and_workspace (MUST be blocked even when m06 provisioned worker sandbox!)
    {
        let dir = TestDir::new("r2_hybrid_rev_block");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "hybrid_rev_block.toml",
            &format!(
                r#"
[scenario]
topology = "orchestrator_worker"

[plugins]
enabled = ["m01_exact_search", "m04_state_blackboard", "m06_sandbox_isolation", "m07_deterministic_verifier", "m10_safety_guard", "m11_multi_agent_orchestrator"]

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
adapter_name = "mock-acp-worker"
acp_permission_policy = "approve_safe_only"

[roles.reviewer]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp-reviewer"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display(),
                mock_acp.display()
            ),
        );
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "hybrid audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run();
        assert_failure_diagnostic(
            &out,
            "hybrid external reviewer with write policy under code-audit must fail closed",
        );
        assert!(!dir.exists("mock_acp_output.txt"));
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }));
        assert!(
            !events.iter().any(|e| {
                e.get("agent_id").and_then(Value::as_str) == Some("worker")
                    && matches!(
                        e.pointer("/payload/type").and_then(Value::as_str),
                        Some("external_agent_output" | "blackboard_mutation")
                    )
            }),
            "hybrid upfront reviewer validation must block before worker runs: events={events:?}"
        );
    }
}
