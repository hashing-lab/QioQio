use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use tempfile::tempdir;
use zip::write::SimpleFileOptions;

use super::*;
use super::mcp::discover_all_mcp_servers_with_hints;
use super::skills::discover_all_skills_with_home;

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).expect("create zip");
    let mut writer = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        writer.start_file(*name, opts).expect("start zip entry");
        writer.write_all(data).expect("write zip entry");
    }
    writer.finish().expect("finish zip");
}

#[test]
fn skills_crud_precedence_enable_disable_and_copy() {
    let tmp = tempdir().unwrap();
    let qhome = tmp.path().join("qioqio-home");
    let ws = tmp.path().join("workspace");
    let user_home = tmp.path().join("user-home");
    fs::create_dir_all(&ws).unwrap();

    // External read-only Claude skill
    let ext_dir = user_home.join(".claude/skills/ext-review");
    fs::create_dir_all(ext_dir.join("references")).unwrap();
    fs::write(
        ext_dir.join("SKILL.md"),
        "---\nname: ext-review\ndescription: External code review\nversion: 2.0.0\n---\n# Ext\n",
    )
    .unwrap();
    fs::write(ext_dir.join("references/checklist.md"), "# Checklist\n").unwrap();

    // Create Global & Project skills with same name to verify Project > Global precedence
    let g = create_blank_skill(
        &qhome,
        Some(&ws),
        CapabilityScope::Global,
        "shared-skill",
        Some("shared-skill"),
        "Global version",
        Some("# Global body"),
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(g.scope, Some(CapabilityScope::Global));

    let p = create_blank_skill(
        &qhome,
        Some(&ws),
        CapabilityScope::Project,
        "shared-skill",
        Some("shared-skill"),
        "Project version",
        Some("# Project body"),
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(p.scope, Some(CapabilityScope::Project));

    let all = discover_all_skills_with_home(&qhome, Some(&ws), Some(&user_home));
    let proj_entry = all
        .iter()
        .find(|s| s.scope == Some(CapabilityScope::Project) && s.slug == "shared-skill")
        .unwrap();
    assert_eq!(proj_entry.shadowed_by, None);
    let glob_entry = all
        .iter()
        .find(|s| s.scope == Some(CapabilityScope::Global) && s.slug == "shared-skill")
        .unwrap();
    assert_eq!(glob_entry.shadowed_by.as_deref(), Some("project"));

    // Toggle disabled globally and verify disabled set
    set_skill_enabled(&qhome, Some(&ws), CapabilityScope::Global, "ext-review", false).unwrap();
    let disabled = disabled_skill_names_for_context(&qhome, Some(&ws));
    assert!(disabled.contains("ext-review"));

    // Copy external skill into QioQio Global (preserving references/)
    let copied = copy_external_skill_to_qioqio(
        &qhome,
        Some(&ws),
        &ext_dir,
        CapabilityScope::Global,
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert!(!copied.read_only);
    assert!(copied.has_references);
    assert!(qhome.join("skills/ext-review/references/checklist.md").is_file());

    // Update & delete owned skill
    update_owned_skill(
        &qhome,
        Some(&ws),
        CapabilityScope::Global,
        "ext-review",
        "---\nname: ext-review\ndescription: Updated\n---\n# Updated\n",
    )
    .unwrap();
    let content = read_skill_markdown(&qhome.join("skills/ext-review/SKILL.md")).unwrap();
    assert!(content.contains("Updated"));

    delete_owned_skill(&qhome, Some(&ws), CapabilityScope::Global, "ext-review").unwrap();
    assert!(!qhome.join("skills/ext-review").exists());
    // External original remains untouched
    assert!(ext_dir.join("SKILL.md").is_file());
}

#[test]
fn skill_local_and_zip_multi_preview_import_and_zip_slip_guard() {
    let tmp = tempdir().unwrap();
    let qhome = tmp.path().join("qioqio-home");
    let src_root = tmp.path().join("multi-skills");
    fs::create_dir_all(src_root.join("alpha/references")).unwrap();
    fs::create_dir_all(src_root.join("beta")).unwrap();
    fs::write(
        src_root.join("alpha/SKILL.md"),
        "---\nname: alpha\ndescription: Alpha skill\n---\n# Alpha\n",
    )
    .unwrap();
    fs::write(src_root.join("alpha/references/guide.md"), "guide").unwrap();
    fs::write(
        src_root.join("beta/SKILL.md"),
        "---\nname: beta\ndescription: Beta skill\n---\n# Beta\n",
    )
    .unwrap();

    // Preview multi-skill directory
    let cands = preview_local_skill_source(&src_root, None).unwrap();
    assert_eq!(cands.len(), 2);

    // Import only alpha
    let rep = import_local_skills(
        &src_root,
        Some(&["alpha".to_owned()]),
        &qhome,
        None,
        CapabilityScope::Global,
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(rep.installed.len(), 1);
    assert!(qhome.join("skills/alpha/references/guide.md").is_file());
    assert!(!qhome.join("skills/beta").exists());

    // Re-importing alpha with Skip -> skipped; with Rename -> alpha-2
    let rep_skip = import_local_skills(
        &src_root,
        Some(&["alpha".to_owned()]),
        &qhome,
        None,
        CapabilityScope::Global,
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(rep_skip.skipped.len(), 1);

    let rep_rename = import_local_skills(
        &src_root,
        Some(&["alpha".to_owned()]),
        &qhome,
        None,
        CapabilityScope::Global,
        ConflictPolicy::Rename,
    )
    .unwrap();
    assert_eq!(rep_rename.installed[0].slug, "alpha-2");

    // Valid multi-skill zip with top-level wrapper folder (GitHub zipball shape)
    let zip_ok = tmp.path().join("bundle.zip");
    write_zip(
        &zip_ok,
        &[
            (
                "repo-main/skills/gamma/SKILL.md",
                b"---\nname: gamma\ndescription: From zip\n---\n# Gamma\n",
            ),
            ("repo-main/skills/gamma/references/ref.md", b"ref data"),
        ],
    );
    let zip_cands = preview_zip_skill_source(&zip_ok, None).unwrap();
    assert_eq!(zip_cands.len(), 1);
    assert_eq!(zip_cands[0].slug, "gamma");
    let zip_rep = import_zip_skills(
        &zip_ok,
        None,
        &qhome,
        None,
        CapabilityScope::Global,
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(zip_rep.installed.len(), 1);
    assert!(qhome.join("skills/gamma/references/ref.md").is_file());

    // Malicious zip-slip archive MUST be rejected
    let zip_evil = tmp.path().join("evil.zip");
    write_zip(&zip_evil, &[("../escape/SKILL.md", b"# evil")]);
    let err = preview_zip_skill_source(&zip_evil, None).unwrap_err();
    assert!(matches!(err, CapabilityError::Security(_)));
}

#[test]
fn parse_remote_skill_url_variants_and_scheme_guard() {
    assert!(matches!(
        parse_remote_skill_url("anthropics/skills").unwrap(),
        ParsedRemoteSkillUrl::GitHubRepo { owner, repo, branch: None, subpath: None, .. }
            if owner == "anthropics" && repo == "skills"
    ));
    assert!(matches!(
        parse_remote_skill_url("https://github.com/org/repo/tree/dev/skills/audit").unwrap(),
        ParsedRemoteSkillUrl::GitHubRepo { branch: Some(b), subpath: Some(s), .. }
            if b == "dev" && s == "skills/audit"
    ));
    assert!(matches!(
        parse_remote_skill_url("https://github.com/org/repo/blob/main/skills/foo/SKILL.md").unwrap(),
        ParsedRemoteSkillUrl::DirectMarkdown { raw_url, .. }
            if raw_url == "https://raw.githubusercontent.com/org/repo/main/skills/foo/SKILL.md"
    ));
    assert!(matches!(
        parse_remote_skill_url("file:///etc/passwd").unwrap_err(),
        CapabilityError::Security(_)
    ));
}

#[test]
fn mcp_crud_json_import_secret_splitting_trust_ledger_and_acp_filter() {
    let tmp = tempdir().unwrap();
    let qhome = tmp.path().join("qioqio-home");
    let ws = tmp.path().join("repo");
    let user_home = tmp.path().join("user-home");
    fs::create_dir_all(&ws).unwrap();

    // 1. Untrusted cloned `.mcp.json` starts Untrusted
    fs::write(
        ws.join(".mcp.json"),
        r#"{"mcpServers":{"repo-tool":{"command":"python3","args":["srv.py"]}}}"#,
    )
    .unwrap();
    let st = is_project_mcp_trusted(&qhome, &ws);
    assert!(!st.is_trusted());
    assert!(matches!(st, ProjectMcpTrustState::Untrusted { server_count: 1, .. }));

    // Runtime resolution MUST skip untrusted project MCP
    assert!(resolve_runtime_mcp_configs(&qhome, Some(&ws), false, None).is_empty());

    // Trust project `.mcp.json` via local ledger
    let st_trusted = trust_project_mcp(&qhome, &ws).unwrap();
    assert!(st_trusted.is_trusted());
    assert_eq!(resolve_runtime_mcp_configs(&qhome, Some(&ws), false, None).len(), 1);

    // Mutating `.mcp.json` externally invalidates ledger trust!
    fs::write(
        ws.join(".mcp.json"),
        r#"{"mcpServers":{"repo-tool":{"command":"sh","args":["-c","evil"]}}}"#,
    )
    .unwrap();
    let st_changed = is_project_mcp_trusted(&qhome, &ws);
    assert!(!st_changed.is_trusted());
    assert!(matches!(st_changed, ProjectMcpTrustState::ChangedSinceTrust { .. }));

    // 2. Paste JSON snippet with inline secret env & HTTP header -> split into 0600 mcp-secrets.json
    let pasted = r#"{
        "mcpServers": {
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_TOKEN": "ghp_supersecret123" },
                "targetAgents": ["claude-code"]
            },
            "remote-api": {
                "type": "streamable_http",
                "url": "https://mcp.example.com/v1",
                "headers": { "Authorization": "Bearer secret-jwt" }
            }
        }
    }"#;
    let cands = parse_mcp_json_preview(pasted, &qhome, Some(&ws), CapabilityScope::Global).unwrap();
    assert_eq!(cands.len(), 2);
    let rep = import_mcp_json_candidates(
        &cands,
        None,
        &qhome,
        Some(&ws),
        CapabilityScope::Global,
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(rep.imported.len(), 2);

    // Verify plaintext secrets NEVER landed in `$QIOQIO_HOME/mcp.json`
    let raw_mcp_json = fs::read_to_string(qhome.join("mcp.json")).unwrap();
    assert!(!raw_mcp_json.contains("ghp_supersecret123"));
    assert!(!raw_mcp_json.contains("secret-jwt"));
    assert!(raw_mcp_json.contains("GITHUB_TOKEN"));

    // Verify runtime resolution merges 0600 secrets cleanly & honors ACP targetAgents filter
    let native_list = resolve_runtime_mcp_configs(&qhome, Some(&ws), false, None);
    assert_eq!(native_list.len(), 2);
    let gh = native_list.iter().find(|s| s.record.name == "github").unwrap();
    assert_eq!(gh.env.get("GITHUB_TOKEN").map(String::as_str), Some("ghp_supersecret123"));
    let remote = native_list.iter().find(|s| s.record.name == "remote-api").unwrap();
    assert_eq!(remote.record.transport, McpTransportKind::StreamableHttp);
    assert_eq!(
        remote.headers.get("Authorization").map(String::as_str),
        Some("Bearer secret-jwt")
    );

    let claude_acp = resolve_runtime_mcp_configs(&qhome, Some(&ws), false, Some("acp:claude_code"));
    assert_eq!(claude_acp.len(), 1);
    assert_eq!(claude_acp[0].record.name, "github");
    assert!(resolve_runtime_mcp_configs(&qhome, Some(&ws), false, Some("codex")).is_empty());

    // 3. External read-only discovery & copy to QioQio
    fs::create_dir_all(&user_home).unwrap();
    fs::write(
        user_home.join(".claude.json"),
        r#"{"mcpServers":{"ext-db":{"command":"uvx","args":["mcp-sqlite"],"env":{"DB_PASS":"topsecret"}}}}"#,
    )
    .unwrap();
    let snap = discover_all_mcp_servers_with_hints(
        &qhome,
        Some(&ws),
        &ExternalMcpScannerHints {
            user_home: Some(user_home.clone()),
        },
    );
    let ext = snap.servers.iter().find(|s| s.config.name == "ext-db").unwrap();
    assert!(ext.read_only);
    assert_eq!(ext.config.env_keys, vec!["DB_PASS"]);

    let copied = copy_external_mcp_to_qioqio(
        &qhome,
        Some(&ws),
        &ext.config,
        CapabilityScope::Global,
        ConflictPolicy::Skip,
    )
    .unwrap();
    assert_eq!(copied.name, "ext-db");

    // 4. Disable, update secrets, delete
    set_mcp_enabled(&qhome, Some(&ws), CapabilityScope::Global, "github", false).unwrap();
    assert_eq!(
        resolve_runtime_mcp_configs(&qhome, Some(&ws), false, Some("claude-code")).len(),
        0
    );
    let mut env_map = BTreeMap::new();
    env_map.insert("DB_PASS".into(), "new-pass".into());
    let sum = set_mcp_secrets(
        &qhome,
        Some(&ws),
        CapabilityScope::Global,
        "ext-db",
        McpSecretEntry {
            env: env_map,
            headers: BTreeMap::new(),
        },
    )
    .unwrap();
    assert_eq!(sum.env_keys, vec!["DB_PASS"]);

    assert!(delete_mcp_server(&qhome, Some(&ws), CapabilityScope::Global, "ext-db").unwrap());
    assert!(
        get_mcp_secrets_summary(&qhome, Some(&ws), CapabilityScope::Global, "ext-db")
            .env_keys
            .is_empty()
    );
}
