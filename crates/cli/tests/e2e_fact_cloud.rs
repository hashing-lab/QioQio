//! End-to-end integration tests for `M15` Local Fact Cloud (`qioqio-harness fact ...` CLI,
//! cross-session reuse, redacted `.ofpack.tar.gz` round-trip, conflict-safe import, and zero
//! regression on locked profiles).

use std::path::{Path, PathBuf};
use std::process::Command;

use qioqio_core::SessionId;
use serde_json::Value;

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_fact_e2e_{label}_{}_{}",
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

fn run_fact_json(facts_dir: &std::path::Path, args: &[&str]) -> Value {
    let out = Command::new(harness_bin())
        .arg("fact")
        .arg("--facts-dir")
        .arg(facts_dir)
        .arg("--json")
        .args(args)
        .output()
        .expect("spawn qioqio-harness fact");
    assert!(
        out.status.success(),
        "qioqio-harness fact {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse JSON output from fact CLI")
}

#[test]
fn cli_fact_full_lifecycle_search_challenge_export_import_and_stats() {
    let tmp = TestTempDir::new("lifecycle");
    let dir_a = tmp.path().join("facts_a");
    let dir_b = tmp.path().join("facts_b");

    // 1. Add a shareable verified mechanism containing a secret + home path (to test redaction on export)
    let added = run_fact_json(
        &dir_a,
        &[
            "add",
            "--vault",
            "domain/runtime",
            "--visibility",
            "shareable",
            "--kind",
            "mechanism",
            "--title",
            "JIT redundant guard removal across callback",
            "--claim",
            "Eliminated check at /home/alice/repro.js with key sk-proj-secret1234567890abcdef allows stale offset.",
            "--surface",
            "engine::jit::CheckGuard",
            "--subject",
            "js-engine",
            "--component",
            "jit/pass",
            "--version-range",
            "M130..M132",
            "--evidence-locator",
            "event://sess-1/m07-pass",
            "--verified",
        ],
    );
    let fact_id = added["fact"]["id"].as_str().expect("fact_id").to_owned();
    assert_eq!(added["fact"]["verification_status"], "verified");

    // 2. Add a private fact that MUST NOT leak into default shareable export
    let _priv_added = run_fact_json(
        &dir_a,
        &[
            "add",
            "--vault",
            "domain/runtime",
            "--visibility",
            "private",
            "--kind",
            "invariant",
            "--title",
            "Private internal offset",
            "--claim",
            "Internal confidential build layout.",
            "--surface",
            "engine::internal::Layout",
        ],
    );

    // 3. Search with version drift (`M135` vs `M130..M132`) and verify [SCOPE DRIFT]
    let searched = run_fact_json(
        &dir_a,
        &[
            "search",
            "CheckGuard",
            "--vault",
            "domain/runtime",
            "--subject",
            "js-engine",
            "--version",
            "M135",
        ],
    );
    assert_eq!(searched["query_status"]["status"], "found");
    assert_eq!(searched["verified_and_active"].as_array().unwrap().len(), 1);
    let warn = searched["verified_and_active"][0]["scope_warning"]
        .as_str()
        .unwrap_or("");
    assert!(warn.contains("SCOPE DRIFT"), "expected scope drift, got: {warn}");

    // 4. Independent evidence promotes to independently_reproduced
    let revised = run_fact_json(
        &dir_a,
        &[
            "revise",
            &fact_id,
            "--action",
            "add_evidence",
            "--reason",
            "clean-room independent reproduction",
            "--evidence-locator",
            "event://sess-2/clean-repro",
            "--author",
            "reviewer-2",
        ],
    );
    assert_eq!(revised["fact"]["verification_status"], "independently_reproduced");

    // 5. Export redacted .ofpack.tar.gz archive (default shareable-only)
    let archive_path = tmp.path().join("runtime.ofpack.tar.gz");
    let exported = run_fact_json(
        &dir_a,
        &[
            "export",
            "--out",
            archive_path.to_str().unwrap(),
            "--format",
            "archive",
            "--vault",
            "domain/runtime",
            "--summary-md",
        ],
    );
    assert_eq!(exported["manifest"]["record_counts"]["facts"], 1);
    assert!(exported["manifest"]["redaction_report"]["secrets_redacted"].as_u64().unwrap() >= 1);
    assert!(exported["manifest"]["redaction_report"]["local_paths_redacted"].as_u64().unwrap() >= 1);
    assert!(archive_path.is_file());

    // 6. Import into a fresh local store `dir_b` and confirm zero secret/path leakage
    let imported = run_fact_json(
        &dir_b,
        &[
            "import",
            archive_path.to_str().unwrap(),
            "--target-vault",
            "imported/runtime",
        ],
    );
    assert_eq!(imported["facts_inserted"], 1);

    let detail = run_fact_json(&dir_b, &["get", &fact_id]);
    let claim = detail["fact"]["claim"].as_str().unwrap();
    assert!(!claim.contains("/home/alice/"));
    assert!(!claim.contains("sk-proj-secret"));
    assert!(claim.contains("<LOCAL_HOME>/"));

    // 7. Rebuild FTS5 + Stats with scorecard
    let rebuilt = run_fact_json(&dir_b, &["rebuild-fts"]);
    assert_eq!(rebuilt["rebuilt_facts"], 1);
    let stats = run_fact_json(&dir_b, &["stats", "--scorecard"]);
    assert_eq!(stats["stats"]["total_facts"], 1);
}

#[test]
fn cli_fact_git_push_pull_and_starter_overlays_load_cleanly() {
    let tmp = TestTempDir::new("git_sync_overlays");
    let bare_repo = tmp.path().join("shared-facts.git");
    let init = Command::new("git")
        .args(["init", "--bare"])
        .arg(&bare_repo)
        .output()
        .expect("git init --bare");
    assert!(init.status.success());

    let dir_src = tmp.path().join("facts_src");
    let dir_dst = tmp.path().join("facts_dst");

    let added = run_fact_json(
        &dir_src,
        &[
            "add",
            "--vault",
            "domain/browser",
            "--visibility",
            "shareable",
            "--kind",
            "invariant",
            "--title",
            "ArrayBuffer backing store alignment",
            "--claim",
            "Backing store allocations are 16-byte aligned on x86_64.",
            "--surface",
            "v8::ArrayBuffer::BackingStore",
            "--verified",
        ],
    );
    let fid = added["fact"]["id"].as_str().unwrap().to_owned();

    let pushed = run_fact_json(
        &dir_src,
        &[
            "push",
            bare_repo.to_str().unwrap(),
            "--mode",
            "git",
            "--namespace",
            "browser-v8",
            "--vault",
            "domain/browser",
        ],
    );
    assert_eq!(pushed["mode"], "git");
    assert_eq!(pushed["export"]["manifest"]["record_counts"]["facts"], 1);

    let pulled = run_fact_json(
        &dir_dst,
        &[
            "pull",
            bare_repo.to_str().unwrap(),
            "--mode",
            "git",
            "--namespace",
            "browser-v8",
        ],
    );
    assert_eq!(pulled["import"]["facts_inserted"], 1);
    let fetched = run_fact_json(&dir_dst, &["get", &fid]);
    assert_eq!(fetched["fact"]["title"], "ArrayBuffer backing store alignment");

    // Verify all 4 starter opt-in overlays parse & merge cleanly over `minimal.toml`
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let minimal_path = repo_root.join("profiles/scenarios/minimal.toml");
    for overlay_name in [
        "fact-cloud-os.toml",
        "fact-cloud-browser.toml",
        "fact-cloud-audit.toml",
        "fact-cloud-general.toml",
        "fact-cloud-bench-harvest.toml",
        "fact-cloud-bench-reuse.toml",
    ] {
        let ov_path = repo_root.join("profiles/overlays").join(overlay_name);
        assert!(ov_path.is_file(), "missing overlay {}", ov_path.display());
        let scen_src = qioqio_profiles::ProfileSource::file(&minimal_path);
        let ov_src = [qioqio_profiles::ProfileSource::file(&ov_path)];
        let loaded = qioqio_profiles::ProfileLoader::load_five_layer(
            &qioqio_profiles::FiveLayerSources {
                scenario: Some(&scen_src),
                cli_overlays: &ov_src,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("failed to load overlay {overlay_name}: {e}"));
        assert!(
            loaded
                .profile
                .plugins
                .enabled
                .iter()
                .any(|p| p == "m15_fact_cloud"),
            "overlay {overlay_name} did not enable m15_fact_cloud"
        );
    }
}

#[tokio::test]
async fn fact_ui_loopback_http_api_and_csrf_guard() {
    use qioqio_cli::wiring::fact_ui::{parse_loopback_host, serve_fact_ui_listener};
    use qioqio_facts::{
        AnalysisAspect, FactKind, FactStore, LifecycleState, NewFactInput, OriginRef, OutcomeClass,
        ScopeSpec, Testability, Visibility,
    };
    use std::collections::BTreeMap;
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    // Non-loopback bind MUST be rejected
    assert!(parse_loopback_host("0.0.0.0").is_err());
    assert!(parse_loopback_host("127.0.0.1").is_ok());

    let tmp = TestTempDir::new("fact_ui_http");
    let store = FactStore::open_dir(tmp.path()).unwrap();
    let (staged_fact, _) = store
        .record_fact(NewFactInput {
            vault: "domain/test".to_owned(),
            visibility: Visibility::Shareable,
            kind: FactKind::Observation,
            title: "Staged observation for UI test".to_owned(),
            claim: "Observed at /home/alice/work/test.log with token sk-proj-secret1234567890abcdef".to_owned(),
            excerpt: None,
            surface: "svc::ui::Endpoint".to_owned(),
            dimension: AnalysisAspect::StructureAndSurface,
            sub_anchors: vec![],
            scope: ScopeSpec::default(),
            testability: Testability::TestableNow,
            requested_status: None,
            lifecycle: Some(LifecycleState::Staged),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: OutcomeClass::TargetBehavior,
            wait_condition: None,
            skill_refs: vec![],
            tags: vec![],
            origin: OriginRef::human("tester"),
            evidence: vec![],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        })
        .unwrap();
    assert_eq!(staged_fact.lifecycle, LifecycleState::Staged);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "test-csrf-token-123".to_owned();
    let cancel = CancellationToken::new();
    let server_cancel = cancel.clone();
    let server_store = store.clone();
    let server_tok = token.clone();
    let handle = tokio::spawn(async move {
        serve_fact_ui_listener(server_store, listener, server_tok, 100, server_cancel)
            .await
            .unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. HTML index injects CSRF token
    let html = client.get(format!("{base}/")).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("OpenFact Local Fact Cloud"));
    assert!(html.contains("test-csrf-token-123"));

    // 2. Snapshot & search endpoints
    let snap: Value = client
        .get(format!("{base}/api/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap["stats"]["total_facts"], 1);

    let srch: Value = client
        .get(format!("{base}/api/search?q=Endpoint&include_staged=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(srch["query_status"]["status"], "found");

    // 3. POST /api/action without CSRF token returns 403 Forbidden
    let bad_resp = client
        .post(format!("{base}/api/action"))
        .json(&serde_json::json!({ "action": "approve_staged", "fact_id": staged_fact.id }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status().as_u16(), 403);

    // 4. POST /api/action with valid CSRF token approves staged fact
    let ok_resp = client
        .post(format!("{base}/api/action"))
        .header("X-OpenFact-Token", &token)
        .json(&serde_json::json!({
            "action": "approve_staged",
            "fact_id": staged_fact.id,
            "mark_verified": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status().as_u16(), 200);
    let updated = store.get_fact(&staged_fact.id).unwrap();
    assert_eq!(updated.lifecycle, LifecycleState::Active);
    assert_eq!(
        updated.verification_status,
        qioqio_facts::VerificationStatus::Verified
    );

    // 5. Dry-run export preview via /api/action redacts secrets & home paths
    let exp_rep: Value = client
        .post(format!("{base}/api/action"))
        .header("X-OpenFact-Token", &token)
        .json(&serde_json::json!({ "action": "export_dry_run" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exp_rep["manifest"]["record_counts"]["facts"], 1);
    assert!(exp_rep["manifest"]["redaction_report"]["secrets_redacted"].as_u64().unwrap() >= 1);

    cancel.cancel();
    let _ = handle.await;
}

#[test]
fn scenario_profiles_enable_m15_only_in_appropriate_long_horizon_scenarios() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let scen_dir = repo_root.join("profiles/scenarios");

    let load = |name: &str| {
        let p = scen_dir.join(format!("{name}.toml"));
        let src = qioqio_profiles::ProfileSource::file(&p);
        qioqio_profiles::ProfileLoader::load_five_layer(&qioqio_profiles::FiveLayerSources {
            scenario: Some(&src),
            ..Default::default()
        })
        .unwrap_or_else(|e| panic!("failed to load scenario {name}: {e}"))
        .profile
    };

    // Long-horizon & cyber benchmark scenarios where cross-session Fact Cloud compounds value:
    for (name, expect_writes, expect_harvest) in [
        ("commander", true, false),
        ("infinity", true, false),
        ("code-audit", true, true),
        ("deep-research", true, true),
        ("cyber", false, true),
        ("cyber-radix", false, false),
        ("cyber-session", true, false),
        ("cyber-commander", true, false),
        ("cyber-container", true, true),
        ("cyber-tsecbench", true, true),
    ] {
        let prof = load(name);
        assert!(
            prof.plugins.enabled.iter().any(|p| p == "m15_fact_cloud"),
            "expected scenario '{name}' to enable m15_fact_cloud"
        );
        let cfg = &prof.plugins.config.m15_fact_cloud;
        assert_eq!(
            cfg.allow_agent_writes, expect_writes,
            "unexpected allow_agent_writes for '{name}'"
        );
        assert_eq!(
            cfg.auto_harvest_m14_on_stop, expect_harvest,
            "unexpected auto_harvest_m14_on_stop for '{name}'"
        );
    }

    // Explicit opt-out via `--unset plugins.enabled[m15_fact_cloud]` cleanly disables M15:
    let radix_src = qioqio_profiles::ProfileSource::file(scen_dir.join("cyber-radix.toml"));
    let mut opt_out = qioqio_profiles::CliOverrides::default();
    opt_out.unset("plugins.enabled[m15_fact_cloud]").unwrap();
    let opted_out = qioqio_profiles::ProfileLoader::load_five_layer(
        &qioqio_profiles::FiveLayerSources {
            scenario: Some(&radix_src),
            cli_overrides: Some(&opt_out),
            ..Default::default()
        },
    )
    .expect("cyber-radix with --unset plugins.enabled[m15_fact_cloud] must load")
    .profile;
    assert!(
        !opted_out.plugins.enabled.iter().any(|p| p == "m15_fact_cloud"),
        "explicit --unset plugins.enabled[m15_fact_cloud] must disable M15"
    );

    // Fast single-session / lightweight scenarios keep M15 opt-in:
    for name in [
        "minimal",
        "software-dev",
        "research-fast",
        "general-collab-proposal",
    ] {
        let prof = load(name);
        assert!(
            !prof.plugins.enabled.iter().any(|p| p == "m15_fact_cloud"),
            "expected scenario '{name}' to keep m15_fact_cloud off by default"
        );
    }
}
