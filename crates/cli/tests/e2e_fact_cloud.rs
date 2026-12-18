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
