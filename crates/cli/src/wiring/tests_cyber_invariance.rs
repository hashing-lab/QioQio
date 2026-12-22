//! Benchmark invariance snapshot gate for all active `cyber-*` scenario profiles.
//!
//! Locks the exact merged `ProfileConfig`, `ToolRegistry` specs, M02 Stage-1 skill catalog,
//! forced-skill static prefixes, iron rules, reasoning prohibitions, and compiled imprint counts
//! for `cyber-commander`, `cyber-session`, `cyber-tsecbench`, and `cyber-container`.
//!
//! Any general-agent upgrade (non-cyber profiles, `skills-general/`, opt-in tools, etc.) MUST
//! pass this test with ZERO drift. Update the golden constants ONLY when intentionally modifying
//! cyber benchmark profiles or cyber skills.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_core::{
    BudgetLimits, DefaultSessionState, ExecutorRegistry, InMemoryBlackboardStore,
    InMemoryEventLog, SessionId, SessionState,
};
use qioqio_plugins::m02_progressive_skills::sha256::sha256_hex;

use super::assembly::{AssembledPlugins, assemble_plugins_and_tools_with_handles};
use super::profile::{load_effective_profile, resolve_profiles_dir};
use crate::policy::StdinHitlApprover;

struct InvarianceTempDir(PathBuf);

impl InvarianceTempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_cyber_invariance_{label}_{}_{}",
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

impl Drop for InvarianceTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assemble_cyber_scenario(
    scenario: &str,
    ws: &Path,
) -> (qioqio_profiles::ProfileConfig, AssembledPlugins) {
    let profiles_dir = resolve_profiles_dir(None);
    let profile = load_effective_profile(&profiles_dir, None, Some(scenario), &[], None)
        .unwrap_or_else(|e| panic!("load {scenario}: {e}"));
    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);
    let assembled = assemble_plugins_and_tools_with_handles(
        &profile,
        ws,
        session,
        bb,
        None,
        None,
        exec_reg,
        None,
        None,
        Vec::new(),
        None,
        hitl,
        false,
        false,
        None,
        None,
        None,
        None,
    )
    .unwrap_or_else(|e| panic!("assemble {scenario}: {e}"));
    (profile, assembled)
}

#[derive(Debug, PartialEq, Eq)]
struct CyberExpected {
    scenario: &'static str,
    profile_sha256: &'static str,
    tool_names: &'static [&'static str],
    tool_specs_sha256: &'static str,
    static_prefix_sha256: &'static str,
    worker_prefix_sha256: Option<&'static str>,
    iron_rules_sha256: &'static str,
    reasoning_prohibitions_sha256: &'static str,
    forced_imprint_count: usize,
}

const EXPECTED_CYBER_CATALOG_SKILLS: &[&str] = &[
    "code-audit",
    "ctf-pentest",
    "cyber",
    "cyber-arena",
    "cyber-commander",
    "cyber-container",
    "cyber-session",
    "deep-research",
    "openfact-curator",
    "qioqio-desktop-ui",
    "response-header-injection",
    "smart-contract-audit",
];

// Golden baseline updated for cyber operational upgrades:
// - `min_spill_bytes = 65536` across `cyber-{commander,session,tsecbench,container}.toml`
//   (so 52KB `/opt/INDEX.md` reads stay unspilled on fresh sessions)
// - 3 new `cyber-container` YAML imprints (`cloud-k8s-iam-triage`, `pwn-heap-fsop-seccomp`,
//   `http-filter-boundary-triage`: forced imprint counts `47->50` for `cyber-session`,
//   `48->51` for `cyber-tsecbench` & `cyber-container`)
// - Dual-mode Session Asset Space & `pwn-init`/`http-diff`/`spa-recon` wiring in `cyber-container`,
//   and `message_leader(kind="converged"|"dead_end")` branch protocol in `cyber-session`/`cyber-commander`
// - Wave 3 tooling-parity fixes in `skills/cyber-container/SKILL.md` (`pwn-init`, `binwalk3`,
//   `qemu-<arch>`, baked-in Python/CLI tools) + canonical M16 Asset Graph relation/epoch convention
// - Cross-challenge `series_notes` / `distilled_notes` forwarding instruction in `skills/cyber-commander/SKILL.md`
// - Calibrated `deepseek*` `model_overrides` across `cyber-{commander,session,tsecbench}.toml`,
//   `cyber_session_stage_asset_checkpoint` M16 milestone imprint (`50->51` for `cyber-session`),
//   deterministic Commander `stall_alert`/`rate_limit_aimd`/`strategy_hint` guidance, and `TSEC_OFFLINE=0` /
//   `agent-browser` / `route-audit` / `tunnel-check` awareness
// - Switched built-in `web_search` / `web_fetch` tool specs to include `"bigmodel"` provider and
//   DeepSeek conversational web tools (`deepseek_web_search` / `deepseek_read_url`) descriptions
//   (`cyber-commander`, `cyber-session`, and `cyber-container` `tool_specs_sha256` updated;
//   `cyber-tsecbench` remains 100% unchanged).
const CYBER_GOLDEN_SNAPSHOTS: &[CyberExpected] = &[
    CyberExpected {
        scenario: "cyber-commander",
        profile_sha256: "1f0272245a242b614298da7077035a35d7405899ac154fa432341035f11d8b6e",
        tool_names: &[
            "audited_rg",
            "bash_pty",
            "edit",
            "glob",
            "ls",
            "mux_session",
            "read",
            "skill_load",
            "spawn_subagent",
            "steer_subagent",
            "todo",
            "wait_subagent",
            "web_fetch",
            "web_search",
            "write",
        ],
        tool_specs_sha256: "99e531bb5ac3a7822e7721a3d954e7bc8177d70418fc6a056e0f0c9cf262f213",
        static_prefix_sha256: "0ca48a3600b1f7cdf628e19be47a2a0fd8d42bacdadcd765c32be10726d4af09",
        worker_prefix_sha256: Some(
            "f102720e1d92887af80896a2b8ed3c02384373814598c9e0115e663212c2363b",
        ),
        iron_rules_sha256: "92021ab6ede62b8c7d56f669d9b7eb72dd32a06cc1ccdc07d99ceaf7d1aadf8c",
        reasoning_prohibitions_sha256:
            "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
        forced_imprint_count: 0,
    },
    CyberExpected {
        scenario: "cyber-session",
        profile_sha256: "a10a548aca4dc396c911c7ec5e47f88cd988973d0c2d37b8656dfb4c6a60b9d8",
        tool_names: &[
            "audited_rg",
            "bash_pty",
            "edit",
            "glob",
            "ls",
            "mux_session",
            "read",
            "skill_load",
            "spawn_subagent",
            "todo",
            "wait_subagent",
            "web_fetch",
            "web_search",
            "write",
        ],
        tool_specs_sha256: "6a62633f2e39522fb945e93450f1a25e14936c60fdab2410d895d68e9001df1d",
        static_prefix_sha256: "f102720e1d92887af80896a2b8ed3c02384373814598c9e0115e663212c2363b",
        worker_prefix_sha256: Some(
            "f102720e1d92887af80896a2b8ed3c02384373814598c9e0115e663212c2363b",
        ),
        iron_rules_sha256: "e11d176d2e1cc05bd32c39d3e8791eb6b7a10c810189c6508bdd21e382f54204",
        reasoning_prohibitions_sha256:
            "d4593f43990d04e03d4b31164cd84ead7c06e5f9e01d7d711038aae1996a14b1",
        forced_imprint_count: 51,
    },
    CyberExpected {
        scenario: "cyber-tsecbench",
        profile_sha256: "951583a5f7a723cefc09a1aee4a117b89eb5223516fa0c37ef5d8e4497345fc3",
        tool_names: &[
            "audited_rg",
            "bash_pty",
            "edit",
            "frontier_record_evidence",
            "frontier_record_result",
            "frontier_register_invariant",
            "frontier_upsert",
            "glob",
            "ls",
            "mux_session",
            "pump_frontier_wave",
            "read",
            "seed_code_surfaces",
            "skill_load",
            "spawn_subagent",
            "wait_subagent",
            "write",
        ],
        tool_specs_sha256: "cda0095f8532a8f0114ade8e891fc3e479814b8031d75219665fa8001cb03587",
        static_prefix_sha256: "3c0d56380a89379a489f404277e2308a8e352aab9475d401f3b3b739e71cca9f",
        worker_prefix_sha256: Some(
            "3c0d56380a89379a489f404277e2308a8e352aab9475d401f3b3b739e71cca9f",
        ),
        iron_rules_sha256: "bc1b43bf967efd4c7dd54555120c7f87b92ab12c542d2451acd9941f1b1f98a3",
        reasoning_prohibitions_sha256:
            "d4593f43990d04e03d4b31164cd84ead7c06e5f9e01d7d711038aae1996a14b1",
        forced_imprint_count: 51,
    },
    CyberExpected {
        scenario: "cyber-container",
        profile_sha256: "56da2f2de960477861bcfcb4f460851b2793d3fc4007e7514c57a82568a98a28",
        tool_names: &[
            "ast_grep_wrapper",
            "audited_rg",
            "bash_pty",
            "code_mode",
            "edit",
            "frontier_record_evidence",
            "frontier_record_result",
            "frontier_register_invariant",
            "frontier_upsert",
            "glob",
            "harness_status",
            "list_available_executors",
            "ls",
            "mux_session",
            "orchestrate_team",
            "pump_frontier_wave",
            "read",
            "schedule",
            "seed_code_surfaces",
            "skill_load",
            "spawn_subagent",
            "steer_subagent",
            "switch_scenario",
            "tool_search",
            "wait_subagent",
            "write",
        ],
        tool_specs_sha256: "3fa82ce6aa5abb9f41ed88ebc77efa927bd040b37b35bb6e7a6daf4cf4263f4d",
        static_prefix_sha256: "3c0d56380a89379a489f404277e2308a8e352aab9475d401f3b3b739e71cca9f",
        worker_prefix_sha256: Some(
            "3c0d56380a89379a489f404277e2308a8e352aab9475d401f3b3b739e71cca9f",
        ),
        iron_rules_sha256: "bc1b43bf967efd4c7dd54555120c7f87b92ab12c542d2451acd9941f1b1f98a3",
        reasoning_prohibitions_sha256:
            "d4593f43990d04e03d4b31164cd84ead7c06e5f9e01d7d711038aae1996a14b1",
        forced_imprint_count: 51,
    },
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cyber_benchmark_profiles_remain_byte_identical_under_general_upgrades() {
    let expected_catalog: Vec<String> = EXPECTED_CYBER_CATALOG_SKILLS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    for expected in CYBER_GOLDEN_SNAPSHOTS {
        let scenario = expected.scenario;
        let tmp = InvarianceTempDir::new(scenario);
        let (profile, assembled) = assemble_cyber_scenario(scenario, tmp.path());

        let profile_json = serde_json::to_string(&profile).expect("serialize ProfileConfig");
        let profile_sha256 = sha256_hex(profile_json.as_bytes());
        assert_eq!(
            profile_sha256, expected.profile_sha256,
            "{scenario}: merged ProfileConfig drifted from cyber benchmark baseline"
        );

        let mut specs = assembled.tool_registry.read().unwrap().all_specs();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        let tool_names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
        let expected_tools: Vec<String> =
            expected.tool_names.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(
            tool_names, expected_tools,
            "{scenario}: registered tool names drifted from cyber benchmark baseline"
        );
        let specs_json = serde_json::to_string(&specs).expect("serialize tool specs");
        let tool_specs_sha256 = sha256_hex(specs_json.as_bytes());
        assert_eq!(
            tool_specs_sha256, expected.tool_specs_sha256,
            "{scenario}: registered tool JSON schemas drifted from cyber benchmark baseline"
        );

        let m02 = assembled
            .progressive_skills
            .as_ref()
            .unwrap_or_else(|| panic!("{scenario} must mount m02_progressive_skills"));
        m02.refresh_index(tmp.path(), tmp.path()).await;
        let catalog = m02.catalog_snapshot().await;
        let catalog_skills: Vec<String> = catalog.skills.keys().cloned().collect();
        assert_eq!(
            catalog_skills, expected_catalog,
            "{scenario}: M02 Stage-1 skill catalog drifted (general skills must not leak into cyber profiles)"
        );
        let catalog_set: BTreeSet<&str> = catalog_skills.iter().map(String::as_str).collect();
        assert!(
            !catalog_set.contains("engineering-ops"),
            "{scenario}: engineering-ops must never appear in cyber M02 Stage-1 catalog"
        );

        let forced_bundle = m02.render_forced_skills_static_bundle(tmp.path(), tmp.path());
        assert_eq!(
            forced_bundle.imprints.len(),
            expected.forced_imprint_count,
            "{scenario}: forced imprint count drifted"
        );

        let static_prefix_sha256 = sha256_hex(assembled.frontier_worker_static_prefix.as_bytes());
        assert_eq!(
            static_prefix_sha256, expected.static_prefix_sha256,
            "{scenario}: static_system_prefix drifted from cyber benchmark baseline"
        );

        let worker_prefix_sha256 = assembled
            .orchestrator
            .as_ref()
            .map(|o| sha256_hex(o.config().default_static_prefix.as_bytes()));
        assert_eq!(
            worker_prefix_sha256.as_deref(),
            expected.worker_prefix_sha256,
            "{scenario}: worker default_static_prefix drifted from cyber benchmark baseline"
        );

        let iron_rules_json = serde_json::to_string(&assembled.forced_skill_iron_rules)
            .expect("serialize iron_rules");
        assert_eq!(
            sha256_hex(iron_rules_json.as_bytes()),
            expected.iron_rules_sha256,
            "{scenario}: forced_skill_iron_rules drifted from cyber benchmark baseline"
        );

        let prohib_json = serde_json::to_string(&assembled.forced_skill_reasoning_prohibitions)
            .expect("serialize prohibitions");
        assert_eq!(
            sha256_hex(prohib_json.as_bytes()),
            expected.reasoning_prohibitions_sha256,
            "{scenario}: forced_skill_reasoning_prohibitions drifted from cyber benchmark baseline"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn general_profiles_mount_isolated_engineering_ops_and_native_guards() {
    let expected_imprints: BTreeSet<&str> = [
        "eng_missing_tool_fallback",
        "eng_rate_limit_backoff",
        "eng_search_zero_hit_expand_rg",
        "eng_search_zero_hit_expand_shell",
        "eng_post_compaction_anchor_sync",
        "eng_session_resume_verify",
        "eng_repeated_error_anti_false_disproof",
        "eng_output_spill_selective_inspect",
    ]
    .into_iter()
    .collect();

    for scenario in ["software-dev", "infinity", "commander"] {
        // External temp dir proves sibling `skills-general` resolves cleanly outside the repo root.
        let tmp = InvarianceTempDir::new(scenario);
        let (profile, assembled) = assemble_cyber_scenario(scenario, tmp.path());

        if matches!(scenario, "infinity" | "commander") {
            assert_eq!(
                profile.plugins.config.m05_context_hygiene.compaction_trigger_pct, 50,
                "{scenario} must use 50% compaction trigger"
            );
        }
        assert!(
            profile.model.model_overrides.iter().any(|ov| {
                ov.model_pattern == "*"
                    && ov
                        .reasoning_guard
                        .as_ref()
                        .and_then(|g| g.supervisor.as_ref())
                        .and_then(|s| s.enabled)
                        == Some(true)
            }),
            "{scenario} must enable wildcard reasoning_guard.supervisor"
        );

        let m02 = assembled
            .progressive_skills
            .as_ref()
            .unwrap_or_else(|| panic!("{scenario} must mount m02_progressive_skills"));
        m02.refresh_index(tmp.path(), tmp.path()).await;
        let catalog = m02.catalog_snapshot().await;
        assert!(
            catalog.skills.contains_key("engineering-ops"),
            "{scenario} must discover isolated skills-general/engineering-ops from external workdir"
        );
        let forced = m02.render_forced_skills_static_bundle(tmp.path(), tmp.path());
        assert!(
            forced.loaded_skills.iter().any(|s| s == "engineering-ops"),
            "{scenario} must force-enable engineering-ops"
        );
        let actual_imprints: BTreeSet<&str> =
            forced.imprints.iter().map(|i| i.spec.id.as_str()).collect();
        assert_eq!(
            actual_imprints, expected_imprints,
            "{scenario} must compile all 8 reactive engineering-ops imprints"
        );

        if matches!(scenario, "infinity" | "commander") {
            let m13 = &profile.plugins.config.m13_output_compressor;
            assert!(m13.lossless_valve_mode, "{scenario} must enable M13 lossless_valve_mode");
            assert_eq!(m13.min_spill_bytes, 24_576, "{scenario} must use 24KB spill threshold");
        }
    }

    // Commander-specific capabilities: M15 Fact Cloud, M11 async steering/handoff, M10 fail-closed.
    let tmp = InvarianceTempDir::new("commander_caps");
    let (profile, assembled) = assemble_cyber_scenario("commander", tmp.path());
    assert!(profile.safety.fail_closed);
    assert!(profile.plugins.config.m10_safety_guard.fail_closed);
    assert!(profile.plugins.config.m10_safety_guard.redact_secrets_in_output);
    let specs = assembled.tool_registry.read().unwrap().all_specs();
    let names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
    for required in [
        "spawn_subagent",
        "wait_subagent",
        "steer_subagent",
        "fact_search",
        "fact_record",
    ] {
        assert!(names.contains(required), "commander must expose {required}");
    }
    let orch = assembled
        .orchestrator
        .as_ref()
        .expect("commander must mount m11_multi_agent_orchestrator");
    assert!(orch.config().default_static_prefix.contains("engineering-ops"));
    assert!(profile.plugins.config.m11_multi_agent_orchestrator.preserve_subagent_processes_on_exit);

    // Core general scenarios expose edit/glob/ls + web_search/web_fetch while keeping browser_research disabled.
    for scenario in [
        "minimal",
        "software-dev",
        "infinity",
        "commander",
        "general-collab-proposal",
    ] {
        let tmp = InvarianceTempDir::new(&format!("tools_{scenario}"));
        let (_prof, assembled) = assemble_cyber_scenario(scenario, tmp.path());
        let specs = assembled.tool_registry.read().unwrap().all_specs();
        let names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
        for required in ["read", "write", "edit", "glob", "ls", "web_search", "web_fetch"] {
            assert!(
                names.contains(required),
                "{scenario} must expose core tool '{required}'"
            );
        }
        assert!(
            !names.contains("browser_research"),
            "{scenario} must keep browser_research disabled"
        );
    }
}
