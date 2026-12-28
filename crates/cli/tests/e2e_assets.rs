//! End-to-end integration tests for `M16` Asset Space (`qioqio-harness asset` CLI,
//! 3-layer scope isolation, hard `secret` promotion gate, `AssetLink` matrix, Fact Cloud
//! promotion, and profile/env-activated agent tool execution).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use qioqio_assets::{AssetScope, AssetSpacePaths, AssetStore};
use qioqio_core::SessionId;
use qioqio_facts::FactStore;
use serde_json::{Value, json};

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_assets_e2e_{label}_{}_{}",
            std::process::id(),
            SessionId::new()
        ));
        std::fs::create_dir_all(&dir).expect("create tempdir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn harness_bin() -> &'static str {
    env!("CARGO_BIN_EXE_qioqio-harness")
}

struct ScopeEnv<'a> {
    home_dir: &'a Path,
    global_dir: &'a Path,
    project_dir: &'a Path,
    session_dir: &'a Path,
    facts_dir: &'a Path,
    workdir: &'a Path,
}

fn run_asset_raw(env: &ScopeEnv<'_>, args: &[&str]) -> Output {
    Command::new(harness_bin())
        .arg("asset")
        .arg("--workdir")
        .arg(env.workdir)
        .arg("--session-dir")
        .arg(env.session_dir)
        .arg("--json")
        .args(args)
        .env("QIOQIO_HOME", env.home_dir)
        .env("QIOQIO_ASSETS_GLOBAL_DIR", env.global_dir)
        .env("QIOQIO_ASSETS_PROJECT_DIR", env.project_dir)
        .env("QIOQIO_FACTS_DIR", env.facts_dir)
        .env_remove("QIOQIO_ASSET_SESSION_DIR")
        .output()
        .expect("spawn qioqio-harness asset")
}

fn run_asset_json(env: &ScopeEnv<'_>, args: &[&str]) -> Value {
    let out = run_asset_raw(env, args);
    assert!(
        out.status.success(),
        "qioqio-harness asset {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse JSON output from asset CLI")
}

#[test]
fn cli_asset_full_lifecycle_link_matrix_promote_and_secret_gate() {
    let tmp = TestTempDir::new("lifecycle");
    let workdir = tmp.path().join("workspace");
    let home_dir = tmp.path().join("home");
    let global_dir = tmp.path().join("global_assets");
    let project_dir = tmp.path().join("project_assets");
    let session_dir = tmp.path().join("session_root");
    let facts_dir = tmp.path().join("facts_dir");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    let env = ScopeEnv {
        home_dir: &home_dir,
        global_dir: &global_dir,
        project_dir: &project_dir,
        session_dir: &session_dir,
        facts_dir: &facts_dir,
        workdir: &workdir,
    };

    // Create sample artifact files in workspace
    let sample_blob = workdir.join("capture.bin");
    std::fs::write(&sample_blob, b"BINARY-ARTIFACT-PAYLOAD-001").unwrap();
    let ext_doc = workdir.join("architecture.md");
    std::fs::write(&ext_doc, "# Architecture\nUses scoped asset stores.").unwrap();

    // 1. Put managed_blob, external_ref, and inline note in session scope
    let put_blob = run_asset_json(
        &env,
        &[
            "put",
            "--scope",
            "session",
            "--kind",
            "file",
            "--title",
            "Captured payload artifact",
            "--summary",
            "Raw binary capture from session run",
            "--file",
            sample_blob.to_str().unwrap(),
            "--tag",
            "capture",
            "--tag",
            "binary",
            "--attrs",
            r#"{"format":"raw","lane":1}"#,
        ],
    );
    let blob_id = put_blob["asset"]["id"].as_str().unwrap().to_owned();
    let blob_local = put_blob["asset"]["local_path"].as_str().unwrap().to_owned();
    assert!(Path::new(&blob_local).is_file());
    assert_eq!(put_blob["asset"]["storage_mode"], "managed_blob");

    let put_ext = run_asset_json(
        &env,
        &[
            "put",
            "--scope",
            "session",
            "--kind",
            "document",
            "--title",
            "Architecture doc",
            "--file",
            ext_doc.to_str().unwrap(),
            "--external",
            "--tag",
            "docs",
        ],
    );
    let ext_id = put_ext["asset"]["id"].as_str().unwrap().to_owned();
    assert_eq!(put_ext["asset"]["storage_mode"], "external_ref");

    let put_entity = run_asset_json(
        &env,
        &[
            "put",
            "--scope",
            "session",
            "--kind",
            "entity",
            "--title",
            "Primary Gateway",
            "--content",
            "Gateway service component",
        ],
    );
    let entity_id = put_entity["asset"]["id"].as_str().unwrap().to_owned();

    // 2. Put a secret asset in session; reject putting secret directly into project/global
    let bad_secret = run_asset_raw(
        &env,
        &[
            "put",
            "--scope",
            "project",
            "--kind",
            "note",
            "--title",
            "Forbidden project secret",
            "--content",
            "top-secret",
            "--sensitivity",
            "secret",
        ],
    );
    assert!(!bad_secret.status.success());
    assert!(!AssetSpacePaths::db_path(&project_dir).exists());

    let put_secret = run_asset_json(
        &env,
        &[
            "put",
            "--scope",
            "session",
            "--kind",
            "note",
            "--title",
            "Ephemeral session token",
            "--content",
            "tok_session_only_xyz",
            "--sensitivity",
            "secret",
        ],
    );
    let secret_id = put_secret["asset"]["id"].as_str().unwrap().to_owned();
    assert_eq!(put_secret["asset"]["sensitivity"], "secret");

    // 3. List & Search
    let listed = run_asset_json(&env, &["list", "--scope", "session"]);
    assert_eq!(listed["count"], 4);

    let searched = run_asset_json(
        &env,
        &["search", "Gateway", "--scope", "all", "--kind", "entity"],
    );
    assert_eq!(searched["count"], 1);
    assert_eq!(searched["results"][0]["id"], entity_id);

    // 4. Link + Show + Matrix
    let linked = run_asset_json(
        &env,
        &[
            "link",
            "--src",
            &entity_id,
            "--rel",
            "documented_by",
            "--dst",
            &ext_id,
            "--state",
            "verified",
            "--evidence",
            &blob_id,
            "--note",
            "Verified architecture against capture",
            "--scope",
            "session",
        ],
    );
    assert_eq!(linked["state"], "verified");

    let shown = run_asset_json(&env, &["show", &entity_id, "--scope", "session"]);
    assert_eq!(shown["outbound_links"].as_array().unwrap().len(), 1);

    // Add a second unlinked document so matrix --include-unlinked surfaces missing_pairs
    let _doc2 = run_asset_json(
        &env,
        &[
            "put",
            "--scope",
            "session",
            "--kind",
            "document",
            "--title",
            "Secondary Runbook",
            "--content",
            "Runbook text",
        ],
    );

    let matrix = run_asset_json(
        &env,
        &[
            "matrix",
            "--scope",
            "session",
            "--src-kind",
            "entity",
            "--dst-kind",
            "document",
            "--rel",
            "documented_by",
            "--include-unlinked",
        ],
    );
    assert_eq!(matrix["summary"]["verified"], 1);
    assert_eq!(matrix["rows"].as_array().unwrap().len(), 1);
    assert_eq!(matrix["missing_pairs"].as_array().unwrap().len(), 1);

    // 4b. Graph & Path CLI subcommands
    let graph = run_asset_json(
        &env,
        &[
            "graph",
            "--scope",
            "session",
            "--root",
            &entity_id,
            "--direction",
            "outbound",
            "--max-depth",
            "2",
        ],
    );
    assert_eq!(graph["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(graph["edges"].as_array().unwrap().len(), 1);

    let path = run_asset_json(
        &env,
        &[
            "path",
            "--scope",
            "session",
            "--from",
            &entity_id,
            "--to",
            &ext_id,
        ],
    );
    assert_eq!(path["found"], true);
    assert_eq!(path["hop_count"], 1);

    // 5. Hard Secret Promotion Gate: MUST exit non-zero and NOT create target DBs
    for target in ["project", "global", "fact_cloud"] {
        let out = run_asset_raw(
            &env,
            &["promote", &secret_id, "--from", "session", "--to", target],
        );
        assert!(
            !out.status.success(),
            "promote of secret asset to {target} MUST fail with non-zero exit code"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("strictly forbidden"),
            "expected SecretPromotionForbidden on stderr for {target}, got: {stderr}"
        );
    }
    assert!(!AssetSpacePaths::db_path(&project_dir).exists());
    assert!(!AssetSpacePaths::db_path(&global_dir).exists());
    assert!(!facts_dir.join("facts.db").exists());

    // 6. Normal asset promotes cleanly across session -> project -> global and -> fact_cloud
    let prom_proj = run_asset_json(
        &env,
        &["promote", &blob_id, "--from", "session", "--to", "project"],
    );
    assert_eq!(prom_proj["promoted"], true);
    let proj_blob_id = prom_proj["asset"]["id"].as_str().unwrap().to_owned();
    let proj_store = AssetStore::open(&project_dir, AssetScope::Project).unwrap();
    assert_eq!(proj_store.list(None, None, 10).unwrap().len(), 1);

    let prom_glob = run_asset_json(
        &env,
        &[
            "promote",
            &proj_blob_id,
            "--from",
            "project",
            "--to",
            "global",
        ],
    );
    assert_eq!(prom_glob["promoted"], true);
    let glob_store = AssetStore::open(&global_dir, AssetScope::Global).unwrap();
    assert_eq!(glob_store.list(None, None, 10).unwrap().len(), 1);

    let prom_fc = run_asset_json(
        &env,
        &[
            "promote",
            &blob_id,
            "--from",
            "session",
            "--to",
            "fact_cloud",
        ],
    );
    assert_eq!(prom_fc["promoted"], true);
    let fc_store = FactStore::open_dir(&facts_dir).unwrap();
    assert_eq!(fc_store.stats(None).unwrap().total_facts, 1);

    // 7. Delete removes record & unreferenced managed blob from session
    let deleted = run_asset_json(&env, &["delete", &blob_id, "--scope", "session"]);
    assert_eq!(deleted["deleted"], true);
    assert!(!Path::new(&blob_local).exists());
}

#[test]
fn profile_overlay_and_env_mount_asset_tools_end_to_end() {
    let tmp = TestTempDir::new("overlay_run");
    let workdir = tmp.path().join("ws");
    let home_dir = tmp.path().join("home");
    let session_assets = tmp.path().join("session_assets");
    let project_assets = tmp.path().join("project_assets");
    let global_assets = tmp.path().join("global_assets");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    // 1. Profile overlay enabling m16_asset_space loads cleanly and runs mock asset_write + asset_search
    let overlay_path = tmp.path().join("asset-overlay.toml");
    std::fs::write(
        &overlay_path,
        format!(
            r#"
[plugins.enabled]
"$append" = ["m16_asset_space"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m16_asset_space]
global_dir = "{glob}"
project_dir = "{proj}"
inject_session_hint = true
allow_agent_writes = true
"#,
            glob = global_assets.to_string_lossy().replace('\\', "\\\\"),
            proj = project_assets.to_string_lossy().replace('\\', "\\\\"),
        ),
    )
    .unwrap();

    let mock_path = tmp.path().join("mock_assets.json");
    std::fs::write(
        &mock_path,
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "aw_1",
                                "name": "asset_write",
                                "arguments": {
                                    "action": "put",
                                    "scope": "session",
                                    "kind": "note",
                                    "title": "Run recorded asset",
                                    "content": "Captured during mock agent run"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 50, "output_tokens": 20},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "as_1",
                                "name": "asset_search",
                                "arguments": {
                                    "mode": "query",
                                    "scope": "session",
                                    "query": "recorded"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 60, "output_tokens": 15},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Asset written and queried.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 70, "output_tokens": 10},
                        "finish_reason": "stop"
                    }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let run_out = Command::new(harness_bin())
        .args([
            "run",
            "--profile",
            "software-dev",
            "--profile-overlay",
            overlay_path.to_str().unwrap(),
            "--workdir",
            workdir.to_str().unwrap(),
            "--mock-script",
            mock_path.to_str().unwrap(),
            "--prompt",
            "Record and verify asset",
            "--no-progress",
            "--json",
        ])
        .env("QIOQIO_HOME", &home_dir)
        .env("QIOQIO_ASSET_SESSION_DIR", &session_assets)
        .output()
        .expect("run qioqio-harness run");
    assert!(
        run_out.status.success(),
        "qioqio-harness run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );

    let store = AssetStore::open(&session_assets, AssetScope::Session).unwrap();
    let items = store.list(None, None, 10).unwrap();
    assert_eq!(
        items.len(),
        1,
        "expected 1 asset in {}; run stdout:\n{}\nrun stderr:\n{}",
        session_assets.display(),
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
    assert_eq!(items[0].title, "Run recorded asset");

    // 2. QIOQIO_ASSET_SPACE=1 env activation mounts m16_asset_space even without profile overlay
    let agents_out = Command::new(harness_bin())
        .args(["agents", "--profile", "software-dev", "--json"])
        .env("QIOQIO_HOME", &home_dir)
        .env("QIOQIO_ASSET_SPACE", "1")
        .env("QIOQIO_ASSET_SESSION_DIR", &session_assets)
        .output()
        .expect("run qioqio-harness agents");
    assert!(agents_out.status.success());
    let agents_json: Value = serde_json::from_slice(&agents_out.stdout).unwrap();
    let tools = agents_json["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|t| t["name"].as_str() == Some("asset_write"))
    );
    assert!(
        tools
            .iter()
            .any(|t| t["name"].as_str() == Some("asset_search"))
    );

    // 3. Without QIOQIO_ASSET_SPACE / QIOQIO_ASSET_SESSION_DIR / overlay, software-dev stays invariant
    let agents_default = Command::new(harness_bin())
        .args(["agents", "--profile", "software-dev", "--json"])
        .env("QIOQIO_HOME", &home_dir)
        .env_remove("QIOQIO_ASSET_SPACE")
        .env_remove("QIOQIO_ASSET_SESSION_DIR")
        .output()
        .expect("run qioqio-harness agents default");
    assert!(agents_default.status.success());
    let default_json: Value = serde_json::from_slice(&agents_default.stdout).unwrap();
    let default_tools = default_json["tools"].as_array().unwrap();
    assert!(
        !default_tools
            .iter()
            .any(|t| t["name"].as_str() == Some("asset_write"))
    );
    assert!(
        !default_tools
            .iter()
            .any(|t| t["name"].as_str() == Some("asset_search"))
    );
}

#[test]
fn cli_asset_structured_import_upsert_and_subgraph_export() {
    let tmp = TestTempDir::new("structured_import");
    let ws = tmp.path().join("ws");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let csv_path = ws.join("records.csv");
    std::fs::write(
        &csv_path,
        "org,host,endpoint,cert\nOrgA,10.1.0.1,10.1.0.1:443,cert-1\nOrgA,10.1.0.2,10.1.0.2:8443,cert-1\nOrgB,10.2.0.1,10.2.0.1:80,\n",
    )
    .unwrap();
    let tpl_path = ws.join("mapping.json");
    std::fs::write(
        &tpl_path,
        r#"{
  "name": "org-host-endpoint",
  "nodes": [
    {"alias": "org", "kind": "entity", "title_template": "{org}", "subtype": "organization", "attr_columns": ["org"]},
    {"alias": "host", "kind": "entity", "title_template": "{host}", "subtype": "host", "attr_columns": ["host", "org"]},
    {"alias": "ep", "kind": "entity", "title_template": "{endpoint}", "subtype": "service", "attr_columns": ["endpoint", "host"]}
  ],
  "edges": [
    {"src_alias": "org", "rel": "owns", "dst_alias": "host", "state": "discovered"},
    {"src_alias": "host", "rel": "exposes", "dst_alias": "ep", "state": "verified"}
  ]
}"#,
    )
    .unwrap();

    let imp1 = Command::new(harness_bin())
        .args([
            "asset",
            "--workdir",
            ws.to_str().unwrap(),
            "--json",
            "import",
            "--file",
            csv_path.to_str().unwrap(),
            "--scope",
            "project",
            "--template",
            tpl_path.to_str().unwrap(),
        ])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run asset import #1");
    assert!(imp1.status.success(), "stderr: {}", String::from_utf8_lossy(&imp1.stderr));
    let j1: Value = serde_json::from_slice(&imp1.stdout).unwrap();
    assert_eq!(j1["report"]["nodes_created"], 8);
    assert_eq!(j1["report"]["edges_upserted"], 6);

    // Re-importing the same CSV must be idempotent (0 new nodes).
    let imp2 = Command::new(harness_bin())
        .args([
            "asset",
            "--workdir",
            ws.to_str().unwrap(),
            "--json",
            "import",
            "--file",
            csv_path.to_str().unwrap(),
            "--scope",
            "project",
            "--template",
            tpl_path.to_str().unwrap(),
        ])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run asset import #2");
    assert!(imp2.status.success());
    let j2: Value = serde_json::from_slice(&imp2.stdout).unwrap();
    assert_eq!(j2["report"]["nodes_created"], 0);
    assert_eq!(j2["report"]["nodes_updated"], 8);

    // Locate OrgA id and export only OrgA's 2-hop subgraph to CSV (5 nodes: OrgA + 2 hosts + 2 endpoints).
    let store = AssetStore::open(ws.join(".qioqio/assets"), AssetScope::Project).unwrap();
    let org_a = store
        .search(&qioqio_assets::AssetQuery {
            query: "OrgA".to_owned(),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .find(|r| r.title == "OrgA")
        .expect("OrgA entity exists");

    let out_csv = ws.join("org_a.csv");
    let exp = Command::new(harness_bin())
        .args([
            "asset",
            "--workdir",
            ws.to_str().unwrap(),
            "--json",
            "export",
            "--scope",
            "project",
            "--root",
            &org_a.id,
            "--max-depth",
            "2",
            "--out",
            out_csv.to_str().unwrap(),
        ])
        .env("QIOQIO_HOME", &home)
        .output()
        .expect("run asset export");
    assert!(exp.status.success(), "stderr: {}", String::from_utf8_lossy(&exp.stderr));
    let je: Value = serde_json::from_slice(&exp.stdout).unwrap();
    assert_eq!(je["exported"], 5);
    let exported_text = std::fs::read_to_string(&out_csv).unwrap();
    assert!(exported_text.contains("10.1.0.1:443"));
    assert!(!exported_text.contains("10.2.0.1"));
}
