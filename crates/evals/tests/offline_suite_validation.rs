use std::path::{Path, PathBuf};

use qioqio_evals::EvalSuiteManifest;
use qioqio_profiles::load_effective_profile_with_user;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

#[test]
fn core_regression_suite_and_legacy_overlays_resolve_cleanly() {
    let root = repo_root();
    let profiles_dir = root.join("profiles");
    let evals_dir = root.join("evals");
    let manifest_path = evals_dir.join("core_regression_suite.json");
    let raw = std::fs::read_to_string(&manifest_path).expect("read core_regression_suite.json");
    let manifest: EvalSuiteManifest =
        serde_json::from_str(&raw).expect("parse core_regression_suite.json");
    assert!(!manifest.tasks.is_empty(), "suite must contain tasks");

    let empty_home = root.join(".qioqio-nonexistent-eval-test-home");
    for task in &manifest.tasks {
        let mut overlays = Vec::new();
        if let Some(overlay_rel) = &task.profile_overlay {
            let p = evals_dir.join(overlay_rel);
            assert!(
                p.is_file(),
                "task '{}' overlay missing: {}",
                task.id,
                p.display()
            );
            overlays.push(p);
        }
        let (profile, _) = load_effective_profile_with_user(
            &profiles_dir,
            Some(&empty_home),
            task.model_profile.as_deref(),
            Some(&task.profile),
            &overlays,
            None,
        )
        .unwrap_or_else(|e| panic!("task '{}' profile load failed: {e}", task.id));

        if task.id == "t2_audit_m08_citation_retry" {
            assert_eq!(
                profile.scenario.driver,
                qioqio_profiles::DriverKind::Session,
                "t2 legacy mock task must resolve driver = session"
            );
            assert!(
                profile
                    .plugins
                    .enabled
                    .iter()
                    .any(|p| p == "m04_state_blackboard"),
                "t2 legacy mock task must enable m04_state_blackboard"
            );
        }
    }

    // Also verify standalone legacy solidity_audit overlays parse and keep driver = session.
    for rel in ["overlays/solidity_audit.toml", "overlays/solidity_audit_mock.toml"] {
        let p: PathBuf = evals_dir.join(rel);
        let (profile, _) = load_effective_profile_with_user(
            &profiles_dir,
            Some(&empty_home),
            None,
            Some("code-audit"),
            std::slice::from_ref(&p),
            None,
        )
        .unwrap_or_else(|e| panic!("overlay '{}' load failed: {e}", p.display()));
        assert_eq!(
            profile.scenario.driver,
            qioqio_profiles::DriverKind::Session,
            "overlay '{}' must resolve driver = session",
            p.display()
        );
        assert!(
            profile
                .plugins
                .enabled
                .iter()
                .any(|id| id == "m04_state_blackboard"),
            "overlay '{}' must enable m04_state_blackboard",
            p.display()
        );
        if Path::new(rel).file_name().and_then(|s| s.to_str()) == Some("solidity_audit_mock.toml") {
            assert!(
                !profile
                    .plugins
                    .enabled
                    .iter()
                    .any(|id| id == "m08_clean_critic"),
                "solidity_audit_mock.toml must unset m08_clean_critic"
            );
        }
    }
}
