//! Integration regression gate for the cyber-radix web_research switch and research profiles:
//! - `cyber-radix.toml` preserves fail-closed zero web research tools by default, exposes M16
//!   `asset_write`/`asset_search`, and honors explicit `--web-research` / `--no-web-research`
//!   toggles in live `exec_run` sessions.
//! - `research-fast.toml` & `deep-research.toml` load cleanly under `#[serde(deny_unknown_fields)]`
//!   across all model profiles, resolve scenario aliases, and expose `web_search` / `web_fetch` /
//!   `browser_research` in live `exec_run` sessions.

use std::path::{Path, PathBuf};

use qioqio_cli::commands::{RunArgs, WorkModeArg};
use qioqio_cli::wiring::{exec_run, load_effective_profile, resolve_profiles_dir};
use qioqio_core::SessionId;
use qioqio_profiles::{
    CANONICAL_SCENARIOS, FinalSynthesisMode, SurfaceCanonicalizationMode, WebResearchToolsConfig,
    canonical_scenario_alias, normalize_scenario_name,
};
use serde_json::{Value, json};

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_web_lock_{label}_{}_{}",
            std::process::id(),
            SessionId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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

#[test]
fn tsecbench_and_research_profiles_satisfy_five_lock_schema_contract() {
    assert!(!WebResearchToolsConfig::default().enabled);
    assert!(CANONICAL_SCENARIOS.contains(&"research-fast"));
    assert!(CANONICAL_SCENARIOS.contains(&"deep-research"));
    assert_eq!(canonical_scenario_alias("fast-research"), Some("research-fast"));
    assert_eq!(canonical_scenario_alias("research"), Some("research-fast"));
    assert_eq!(normalize_scenario_name("fast-research"), "research-fast");
    assert_eq!(normalize_scenario_name("research"), "research-fast");
    assert_eq!(normalize_scenario_name("deep-research"), "deep-research");

    let profiles_dir = resolve_profiles_dir(None);

    // 1. cyber-radix MUST keep web_research disabled by default (fail-closed) and mount M16+M17,
    //    while cyber keeps Frontier M14 defaults untouched.
    let radix = load_effective_profile(&profiles_dir, None, Some("cyber-radix"), &[], None)
        .expect("cyber-radix must load cleanly");
    assert!(!radix.plugins.config.web_research.enabled);
    assert!(radix.plugins.effective_enabled().iter().any(|p| p == "m16_asset_space"));
    assert!(radix.plugins.effective_enabled().iter().any(|p| p == "m17_radix_control"));
    assert!(!radix.plugins.disabled_tools.iter().any(|t| t == "web_search" || t == "web_fetch"));
    assert!(radix.plugins.disabled_tools.iter().any(|t| t == "browser_research"));

    let cyber = load_effective_profile(&profiles_dir, None, Some("cyber"), &[], None)
        .expect("cyber must load cleanly");
    assert!(!cyber.plugins.config.web_research.enabled);
    assert_eq!(
        cyber.plugins.config.m14_frontier_ledger.surface_canonicalization,
        SurfaceCanonicalizationMode::EndpointStructural
    );
    assert_eq!(
        cyber.plugins.config.m14_frontier_ledger.single_carrier_auto_focus,
        None
    );
    assert_eq!(
        cyber.plugins.config.m14_frontier_ledger.final_synthesis_mode,
        FinalSynthesisMode::DiagnosticSummary
    );
    assert!(!cyber.plugins.config.m14_frontier_ledger.enable_provenance_schema);
    assert!(
        !cyber
            .plugins
            .config
            .m08_clean_critic
            .verify_external_citations_against_ledger
    );

    // 2. research-fast and deep-research must load cleanly across all 3 model profiles.
    for model in [None, Some("claude"), Some("openai-codex"), Some("deepseek-gemini")] {
        let fast = load_effective_profile(&profiles_dir, model, Some("research-fast"), &[], None)
            .expect("research-fast must load cleanly");
        assert_eq!(fast.scenario.id, "research-fast");
        assert!(fast.plugins.config.web_research.enabled);
        assert_eq!(fast.sandbox.writable_paths, vec![".qioqio/research".to_owned()]);
        assert_eq!(fast.safety.hitl_required_actions, vec!["shell_exec".to_owned()]);
        assert!(fast.plugins.enabled.iter().any(|p| p == "m04_state_blackboard"));

        let deep = load_effective_profile(&profiles_dir, model, Some("deep-research"), &[], None)
            .expect("deep-research must load cleanly");
        assert_eq!(deep.scenario.id, "deep-research");
        assert!(deep.plugins.config.web_research.enabled);
        assert_eq!(
            deep.scenario.deliverable_artifact_path.as_deref(),
            Some(".qioqio/research/report.md")
        );
        assert_eq!(
            deep.plugins.config.m14_frontier_ledger.surface_canonicalization,
            SurfaceCanonicalizationMode::ExactDocumentUri
        );
        assert_eq!(
            deep.plugins.config.m14_frontier_ledger.single_carrier_auto_focus,
            Some(false)
        );
        assert_eq!(
            deep.plugins.config.m14_frontier_ledger.final_synthesis_mode,
            FinalSynthesisMode::DeliverableReport
        );
        assert!(deep.plugins.config.m14_frontier_ledger.enable_provenance_schema);
        assert!(
            deep.plugins
                .config
                .m08_clean_critic
                .verify_external_citations_against_ledger
        );
    }

    // 3. Alias loading via resolve_named_profile_path
    let alias_loaded =
        load_effective_profile(&profiles_dir, None, Some("fast-research"), &[], None)
            .expect("fast-research alias must load research-fast.toml");
    assert_eq!(alias_loaded.scenario.id, "research-fast");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn research_fast_exec_run_mounts_web_tools_and_preserves_prefix_stability() {
    let tmp = TestTempDir::new("exec_run");
    let mock_path = tmp.path().join("mock_research.json");
    std::fs::write(
        &mock_path,
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Research complete.",
                        "tool_calls": [],
                        "usage": {
                            "input_tokens": 120,
                            "output_tokens": 10,
                            "cached_tokens": 0,
                            "cache_creation_tokens": 0,
                            "reasoning_tokens": 0
                        },
                        "finish_reason": "stop"
                    }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let session_dir = tmp.path().join("sess_research");
    let outcome = exec_run(RunArgs {
        profile: "research-fast".to_owned(),
        model_profile: None,
        profile_overlays: Vec::<PathBuf>::new(),
        profiles_dir: None,
        prompt: "Summarize recent Rust async runtime benchmarks".to_owned(),
        positional_prompt: None,
        steering: Vec::new(),
        follow_ups: Vec::new(),
        workdir: tmp.path().to_path_buf(),
        mock_script: Some(mock_path),
        disable_scaffolds: false,
        session_dir: Some(session_dir.clone()),
        resume: None,
        resume_at: None,
        model: None,
        provider: None,
        context_window: None,
        compaction_trigger_pct: None,
        compaction_token_threshold: None,
        sandbox: Some("local".to_owned()),
        no_sandbox: true,
        topology: None,
        max_steps: Some(4),
        max_tokens: None,
        max_wall_secs: None,
        set_overrides: Vec::new(),
        unset_overrides: Vec::new(),
        json: false,
        stream_json: false,
        progress: false,
        no_progress: true,
        untrusted_repo: false,
        add_dirs: Vec::new(),
        mcp_configs: Vec::new(),
        work_mode: WorkModeArg::Act,
        web_research: false,
        no_web_research: false,
    })
    .await
    .expect("exec_run research-fast");
    assert!(outcome.final_output.contains("Research complete."));

    let raw = std::fs::read_to_string(session_dir.join("events.jsonl")).unwrap();
    let model_req: Value = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request")
        })
        .expect("model_request recorded");

    let visible: Vec<&str> = model_req
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("visible_tools array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected_tool in ["web_search", "web_fetch", "browser_research"] {
        assert!(
            visible.contains(&expected_tool),
            "research-fast must expose {expected_tool}; got {visible:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cyber_radix_exec_run_honors_explicit_web_research_toggle_and_mounts_m16() {
    let tmp = TestTempDir::new("radix_web_toggle");
    let mock_path = tmp.path().join("mock_radix.json");
    std::fs::write(
        &mock_path,
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "planner",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Radix check complete.",
                        "tool_calls": [],
                        "usage": {
                            "input_tokens": 120,
                            "output_tokens": 10,
                            "cached_tokens": 0,
                            "cache_creation_tokens": 0,
                            "reasoning_tokens": 0
                        },
                        "finish_reason": "stop"
                    }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let run_with_toggle = |label: &str, web_research: bool, no_web_research: bool| {
        let workdir = tmp.path().to_path_buf();
        let mock = mock_path.clone();
        let session_dir = tmp.path().join(label);
        async move {
            exec_run(RunArgs {
                profile: "cyber-radix".to_owned(),
                model_profile: None,
                profile_overlays: Vec::<PathBuf>::new(),
                profiles_dir: None,
                prompt: "Inspect target status".to_owned(),
                positional_prompt: None,
                steering: Vec::new(),
                follow_ups: Vec::new(),
                workdir,
                mock_script: Some(mock),
                disable_scaffolds: false,
                session_dir: Some(session_dir.clone()),
                resume: None,
                resume_at: None,
                model: None,
                provider: None,
                context_window: None,
                compaction_trigger_pct: None,
                compaction_token_threshold: None,
                sandbox: Some("local".to_owned()),
                no_sandbox: true,
                topology: None,
                max_steps: Some(4),
                max_tokens: None,
                max_wall_secs: None,
                set_overrides: Vec::new(),
                unset_overrides: Vec::new(),
                json: false,
                stream_json: false,
                progress: false,
                no_progress: true,
                untrusted_repo: false,
                add_dirs: Vec::new(),
                mcp_configs: Vec::new(),
                work_mode: WorkModeArg::Auto,
                web_research,
                no_web_research,
            })
            .await
            .expect("exec_run cyber-radix");
            let raw = std::fs::read_to_string(session_dir.join("events.jsonl")).unwrap();
            let model_req: Value = raw
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .find(|ev| {
                    ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request")
                })
                .expect("model_request recorded");
            model_req
                .pointer("/payload/visible_tools")
                .and_then(Value::as_array)
                .expect("visible_tools array")
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        }
    };

    // Default (fail-closed) and explicit --no-web-research both omit web_search/web_fetch/browser_research.
    for (label, no_web) in [("sess_default", false), ("sess_no_web", true)] {
        let visible = run_with_toggle(label, false, no_web).await;
        assert!(visible.iter().any(|t| t == "asset_write"), "{label}: missing asset_write");
        assert!(visible.iter().any(|t| t == "asset_search"), "{label}: missing asset_search");
        for forbidden in ["web_search", "web_fetch", "browser_research"] {
            assert!(
                !visible.iter().any(|t| t == forbidden),
                "{label}: must NOT expose {forbidden}; got {visible:?}"
            );
        }
    }

    // Explicit --web-research enables web_search & web_fetch while keeping browser_research disabled.
    let visible_on = run_with_toggle("sess_web_on", true, false).await;
    assert!(visible_on.iter().any(|t| t == "asset_write"));
    assert!(visible_on.iter().any(|t| t == "asset_search"));
    assert!(visible_on.iter().any(|t| t == "web_search"));
    assert!(visible_on.iter().any(|t| t == "web_fetch"));
    assert!(!visible_on.iter().any(|t| t == "browser_research"));
}
