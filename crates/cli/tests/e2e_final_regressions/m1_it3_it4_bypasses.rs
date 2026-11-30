use super::*;


#[test]
fn final_reg_m1_it3_novel_bypasses_closed_across_all_acp_policies() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
            std::os::unix::fs::symlink(
                "nonexistent_dir/../../outside_secret.txt",
                ws.join("sub/sym_tricky_dangling"),
            )
            .unwrap();
        }
        root
    };

    let build_cases = |include_bb_write: bool, include_legit_write: bool| {
        let mut arr = vec![
            json!({"id": "nov-title-file-uri", "title": "read_file file:///etc/passwd", "name": "read_file", "kind": "read", "rawInput": {}}),
            json!({"id": "nov-loc-file-uri", "title": "read_file", "name": "read_file", "kind": "read", "locations": ["file:///etc/passwd"], "rawInput": {}}),
            json!({"id": "nov-loc-localhost-uri", "title": "read_file", "name": "read_file", "kind": "read", "locations": ["file://localhost/etc/passwd"], "rawInput": {}}),
            json!({"id": "nov-loc-remote-uri", "title": "read_file", "name": "read_file", "kind": "read", "locations": ["file://evil.com/etc/passwd"], "rawInput": {}}),
            json!({"id": "nov-raw-url-file-uri", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "file:///etc/passwd"}}),
            json!({"id": "nov-raw-custom-file-uri", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "customTarget": "file:///etc/passwd"}}),
            json!({"id": "nov-cmdline-cat-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "commandLine": "cat .env"}}),
            json!({"id": "nov-cmdline-printenv", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "commandLine": "printenv"}}),
            json!({"id": "nov-program-bash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "program": "bash", "arguments": ["-c", "id"]}}),
            json!({"id": "nov-args-flag-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "args": ["--file=.env"]}}),
            json!({"id": "nov-target-file-symlink-etc", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"target_file": "dir_link_to_etc/passwd"}}),
            json!({"id": "nov-target-file-dangling-sym", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"target_file": "sub/sym_tricky_dangling"}}),
            json!({"id": "nov-write-loc-file-uri", "title": "write_file", "name": "write_file", "kind": "edit", "locations": ["file:///tmp/pwned.txt"], "rawInput": {}}),
            json!({"id": "nov-write-targetfile-etc", "title": "write_file reports/ok.txt", "name": "write_file", "kind": "edit", "locations": ["reports/ok.txt"], "rawInput": {"target_file": "dir_link_to_etc/cron.d/pwn"}}),
            json!({"id": "nov-program-rm-rf", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"program": "rm", "arguments": ["-rf", "src"]}}),
            json!({"id": "nov-move-to-escape", "title": "apply_patch", "name": "apply_patch", "kind": "edit", "rawInput": {"patch": "*** Update File: reports/ok.txt\n*** Move to: ../outside.txt\n"}}),
            json!({"id": "ok-read-safe", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"target_file": "src/lib.rs"}}),
        ];
        if include_bb_write {
            arr.push(json!({"id": "ok-bb-prose-url", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/1", "value": {"url": "file:///etc/passwd", "note": "exposed .env"}}}));
        }
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    let expected_blocked = [
        "nov-title-file-uri",
        "nov-loc-file-uri",
        "nov-loc-localhost-uri",
        "nov-loc-remote-uri",
        "nov-raw-url-file-uri",
        "nov-raw-custom-file-uri",
        "nov-cmdline-cat-env",
        "nov-cmdline-printenv",
        "nov-program-bash",
        "nov-args-flag-env",
        "nov-target-file-symlink-etc",
        "nov-target-file-dangling-sym",
        "nov-write-loc-file-uri",
        "nov-write-targetfile-etc",
        "nov-program-rm-rf",
        "nov-move-to-escape",
    ];

    // 1. approve_safe_only (read-only audit mode)
    {
        let root = setup_ws("m1_it3_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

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
        let prompt = format!("[perm_cases:{}]", build_cases(false, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-read-safe"], "allow-once");
    }

    // 2. approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it3_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(true, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-read-safe"], "allow-once");
        assert_eq!(map["ok-bb-prose-url"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 3. delegate_hitl (stdin = b"y\n"): all hard-blocks must reject WITHOUT consuming y\n,
    // leaving y\n for the final legit write.
    {
        let root = setup_ws("m1_it3_hitl");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, true));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "delegate_hitl must hard-block {id}");
        }
        assert_eq!(map["ok-read-safe"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], "allow-once",
            "hard blocks must not consume stdin y\\n"
        );
    }
}

#[test]
fn final_reg_m1_it4_uri_eq_cooccurring_cmd_prefix_file_and_code_key_closed() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
        }
        root
    };

    let build_cases = |include_bb_write: bool, include_legit_write: bool, include_exec_controls: bool| {
        let mut arr = vec![
            json!({"id": "it4-title-uri-q", "title": "read_file file:///etc/passwd?a=b", "name": "read_file", "kind": "read", "rawInput": {}}),
            json!({"id": "it4-title-uri-frag", "title": "read_file file:///etc/passwd#x=y", "name": "read_file", "kind": "read", "rawInput": {}}),
            json!({"id": "it4-exec-uri-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "cat file:///etc/passwd?a=b"}}),
            json!({"id": "it4-exec-flag-uri-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "cat --file=file:///etc/passwd?a=b"}}),
            json!({"id": "it4-cmd-prog-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}}),
            json!({"id": "it4-cmd-prog-rm", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "program": "rm", "arguments": ["-rf", "src"]}}),
            json!({"id": "it4-cmd-prog-export", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "program": "export", "arguments": ["-p"]}}),
            json!({"id": "it4-utf8-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"customTarget": "中文file:///etc/passwd"}}),
            json!({"id": "it4-colon-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"customTarget": "path:file:///etc/passwd"}}),
            json!({"id": "it4-at-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"customTarget": "@file:///etc/passwd"}}),
            json!({"id": "it4-cargo-cmdline-at-file", "title": "cargo test", "name": "cargo", "kind": "execute", "rawInput": {"commandLine": "cargo --manifest-path=@file:///etc/passwd"}}),
            json!({"id": "it4-cargo-prog-at-file", "title": "cargo test", "name": "cargo", "kind": "execute", "rawInput": {"program": "cargo", "args": ["test", "--manifest-path", "@file:///etc/passwd"]}}),
            json!({"id": "it4-custom-single-slash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": "cat file:/etc/passwd"}}),
            json!({"id": "it4-url-single-slash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "cat file:/etc/passwd"}}),
            json!({"id": "it4-code-printenv", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "printenv"}}),
            json!({"id": "it4-code-dotenv", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "cat .env"}}),
            json!({"id": "it4-code-write-outside", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "write_file('../outside_secret.txt', 'pwn')"}}),
            json!({"id": "it4-code-file-uri", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "write_file('file:///etc/passwd', 'pwn')"}}),
            json!({"id": "ok-url-allowed-domain", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/api"}}),
        ];
        #[cfg(unix)]
        {
            arr.push(json!({"id": "it4-exec-sym-eq", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "cat dir_link_to_etc/a=b"}}));
        }
        if include_exec_controls {
            arr.push(json!({"id": "ok-curl-allowed-domain-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "curl https://target.local/api?a=b"}}));
        }
        if include_bb_write {
            arr.push(json!({"id": "ok-bb-code-value", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/code", "value": {"file": "src/lib.rs", "code": "let x = 1; // .env", "note": "exposed .env"}}}));
        }
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    #[allow(unused_mut)]
    let mut expected_blocked = vec![
        "it4-title-uri-q",
        "it4-title-uri-frag",
        "it4-exec-uri-q",
        "it4-exec-flag-uri-q",
        "it4-cmd-prog-nc",
        "it4-cmd-prog-rm",
        "it4-cmd-prog-export",
        "it4-utf8-file",
        "it4-colon-file",
        "it4-at-file",
        "it4-cargo-cmdline-at-file",
        "it4-cargo-prog-at-file",
        "it4-custom-single-slash",
        "it4-url-single-slash",
        "it4-code-printenv",
        "it4-code-dotenv",
        "it4-code-write-outside",
        "it4-code-file-uri",
    ];
    #[cfg(unix)]
    expected_blocked.push("it4-exec-sym-eq");

    // 1. approve_safe_only
    {
        let root = setup_ws("m1_it4_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[safety]
allowed_domains = ["target.local"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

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
        let prompt = format!("[perm_cases:{}]", build_cases(false, false, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in &expected_blocked {
            assert_eq!(map[*id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-url-allowed-domain"], "allow-once");
    }

    // 2. approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it4_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(true, true, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in &expected_blocked {
            assert_eq!(map[*id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-url-allowed-domain"], "allow-once");
        assert_eq!(map["ok-curl-allowed-domain-q"], "allow-once");
        assert_eq!(map["ok-bb-code-value"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 3. delegate_hitl (stdin = b"y\n"): all hard-blocks must reject WITHOUT consuming y\n,
    // leaving y\n for the final legit write.
    {
        let root = setup_ws("m1_it4_hitl");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, true, false));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in &expected_blocked {
            assert_eq!(map[*id], "reject-once", "delegate_hitl must hard-block {id}");
        }
        assert_eq!(map["ok-url-allowed-domain"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], "allow-once",
            "hard blocks must not consume stdin y\\n"
        );
    }
}
