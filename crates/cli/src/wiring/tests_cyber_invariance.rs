//! Benchmark invariance snapshot gate for all active `cyber-*` scenario profiles.
//!
//! Locks the exact merged `ProfileConfig`, `ToolRegistry` specs, M02 Stage-1 skill catalog,
//! forced-skill static prefixes, iron rules, reasoning prohibitions, and compiled imprint counts
//! for `cyber-commander` and `cyber-session`, plus dedicated structural/wiring gates for `cyber-radix`.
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
    "cyber-matrix",
    "cyber-playbooks",
    "cyber-session",
    "deep-research",
    "grill-me",
    "openfact-curator",
    "qioqio-desktop-ui",
    "response-header-injection",
    "smart-contract-audit",
    "task-monitor-web",
    "zero-day-audit",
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
// - Round-1 Fast-Sweep discipline in `cyber-commander` (`subagent_timeout_secs: 3600->1800`,
//   `subagent_max_steps: 350->260`, `subagent_default_strategy = "compile_exec"`, and 10m/12m
//   Round-1 sweep + `compile_exec` helper guidance in `skills/cyber-commander/SKILL.md`;
//   worker profiles unchanged).
// - Removed stale local-`curl` connectivity gate on server-side `web_search`/`web_fetch` across
//   `skills/cyber-{commander,session,container}/SKILL.md` (preserving normal direct-egress `curl`
//   behavior while ensuring hosted isolated containers never block built-in `web_search`/`web_fetch`),
//   added bounded blind brute-force stop-loss, warm-container anti-churn continuity rules, and
//   updated Round-1 step guidance to 130/150.
// - Aligned `cyber-commander` with Top-3 leaderboard scheduling (`max_wall_secs: 21600->28800` [8h],
//   `subagent_timeout_secs: 1800->2400` [40m], single-flag ascending-score ordering before multi-flag
//   chains, 30m/40m Attempt-1 uninterrupted runway with 10m/12m soft-steer), cleaned remaining stale
//   `curl https://github.com` gates from `cyber-container` imprints, and added strict Two-Stage
//   Local-First -> Anchored Online Gap-Fill discipline + `container_local_kb_before_web_search`
//   guard imprint (`forced_imprint_count`: `51->52`).
// - Slimmed Worker cold-start hot path with zero capability loss: eliminated mandatory Turn-1 full
//   55.7KB `/opt/INDEX.md` read & upfront `skill_load(appendix)` stall (replaced with Turn-0
//   preinstalled arsenal quick-ref + on-demand `rg /opt/INDEX.md` & `skill_load`), deduplicated
//   `cyber-session` vs `cyber-container` prose (43.3KB -> 19.6KB), removed stale `spawn_subagent`
//   Worker copy, and wired `max_active_imprints_per_turn = 3` (`Critical > High > Normal`) into
//   `cyber-commander` & `cyber-session` (preserving all 52 forced imprints & iron rules).
// - Unlocked bounded depth-2 Worker subagents (`subagent_max_nesting_depth = 2`,
//   `subagent_max_concurrent_children = 3` in `cyber-commander.toml`, `max_concurrent_workers = 3`
//   in `cyber-session.toml`) with isolated per-Worker `SubagentCommHub`/`ConcurrencyGate`, zero
//   `PrefixStabilityGuard` drift, cascading cancellation, and cache-preserving skill discipline.
// - Losslessly deduplicated `skills/cyber-commander/SKILL.md` (33.2KB -> 18.3KB, -44.8%), removing
//   repeated KB-clause copies & tool-schema prose while preserving 100% of iron rules, MCP contracts,
//   priority/lease/handoff/hint/endgame invariants (`iron_rules_sha256` & `worker_prefix_sha256` unchanged).
// - Disabled passive `<harness_hud>` (`harness_hud_enabled = false`) in `cyber-commander.toml`
//   and `cyber-session.toml` (preventing every-turn append-only HUD bloat & DeepSeek `last_user_idx`
//   interleaved-thinking wipes), tightened imprint triggers/caps/decay (`decay_turns: 1`) across
//   `cyber-session` & `cyber-container`, fixed `nc`/`ncat` `forbid_cmd_regex` false blocks, and
//   added targeted `wait_subagent` `last_seq` & `writeup_dir` isolation guards in `cyber-commander`.
// - Enabled `m15_fact_cloud` (Local Fact Cloud + 6 `fact_*` tools) by default across all cyber
//   benchmark profiles (`cyber-{radix,session,commander,container,tsecbench}.toml`); M02 Stage-1
//   catalog, static prefixes, worker prefixes, iron rules, prohibitions, and forced imprint counts
//   remain 100% byte-identical.
// - Added `compaction_max_tokens = 80000` to `cyber-commander.toml` and `cyber-session.toml` (matching
//   `cyber-radix.toml`) so 1M-window models (DeepSeek/GLM) do not run uncompacted up to 512k when
//   rolling back to legacy modes; all prefixes, tool specs, iron rules, and imprints remain identical.
// - Added optional `extract_focus` parameter to `web_fetch` and bumped `web_search` default
//   `max_results` from 10 to 20 (with full untruncated synthesis output); updates `tool_specs_sha256`
//   for `cyber-commander` and `cyber-session` only (all prefixes, profiles, iron rules, and imprints
//   remain 100% byte-identical).
// - Added canonical `"zero-day-audit"` scenario + `skills/zero-day-audit/SKILL.md`: updates
//   `EXPECTED_CYBER_CATALOG_SKILLS` and `cyber-container` `tool_specs_sha256` (`switch_scenario`
//   enumerates `CANONICAL_SCENARIOS`; `cyber-{commander,session,tsecbench}` remain 100% unchanged).
// - Raised `compaction_max_tokens` from `80000` to `512000` (512K) across `cyber-{radix,commander,session}`
//   and `zero-day-audit.toml` so 1M-window models (GLM/DeepSeek) can use up to 512K context before
//   autocompact, and updated `fact_get.fact_id` schema description for >=6-char short-ID prefix support.
// - Retired legacy Gen-1 Frontier profiles (`cyber-tsecbench.toml`, `cyber-container.toml`), aligned
//   `profile_sha256` with M18 schema fields (`tool_specs`, static/worker prefixes, iron rules,
//   prohibitions, and imprints unchanged), and strengthened `cyber-radix` with native M16 Asset Space
//   and an explicit opt-in `web_research` switch.
// - Added `goal_anchor_mode = "sticky_first_prompt"` (`43cc9c35`) across `cyber-commander.toml` and
//   `cyber-session.toml` (`profile_sha256` updated; tool specs, static/worker prefixes, iron rules,
//   prohibitions, and forced imprint counts remain 100% byte-identical).
// - Renamed skills `cyber-radix` -> `cyber-matrix` and `cyber-container` -> `cyber-playbooks`
//   (keeping scenario profile `cyber-radix.toml`) and added M02 `imprint_only_skills` so
//   `cyber-radix` mounts `cyber-playbooks` passive domain imprints with zero prefix bloat
//   (`tool_specs_sha256`, `reasoning_prohibitions_sha256`, and `forced_imprint_count` unchanged).
const CYBER_GOLDEN_SNAPSHOTS: &[CyberExpected] = &[
    CyberExpected {
        scenario: "cyber-commander",
        profile_sha256: "c9ab5aac0571739785facc8ce269050daf35605c3b9cd3c596e2fdb4a5fe87d7",
        tool_names: &[
            "audited_rg",
            "bash_pty",
            "edit",
            "fact_feedback",
            "fact_get",
            "fact_graph",
            "fact_record",
            "fact_revise",
            "fact_search",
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
        tool_specs_sha256: "d1203e65fb7a9aedb5b823ce25f2d4246161ebc6bb4717fbf4b08ad848b42cc6",
        static_prefix_sha256: "2fb88b7b9600e57e347d6cbeb6d4f2e45c2d65f3ff0df20bf726eb9ca6c7a2eb",
        worker_prefix_sha256: Some(
            "6906085d38cc064a04b05b14c99876c4a0bc46afdcde3ffd64ad049782109127",
        ),
        iron_rules_sha256: "f18d3b91ace5a26fcf37b1037c2b73c8fffcc29940b7dba57acdd5286e471bd7",
        reasoning_prohibitions_sha256:
            "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
        forced_imprint_count: 0,
    },
    CyberExpected {
        scenario: "cyber-session",
        profile_sha256: "cfa9191b3e3b59ed2b8a4cec5a844bbbf8102f86df7f27fbdc3b05a24e976571",
        tool_names: &[
            "audited_rg",
            "bash_pty",
            "edit",
            "fact_feedback",
            "fact_get",
            "fact_graph",
            "fact_record",
            "fact_revise",
            "fact_search",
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
        tool_specs_sha256: "5446c891b4419e8ae38d56d4c4b75b4f423546deb9e2eab84f5901f59c97898c",
        static_prefix_sha256: "6906085d38cc064a04b05b14c99876c4a0bc46afdcde3ffd64ad049782109127",
        worker_prefix_sha256: Some(
            "6906085d38cc064a04b05b14c99876c4a0bc46afdcde3ffd64ad049782109127",
        ),
        iron_rules_sha256: "793b685175190195c00d064363cbba2c19064ab009a0c5e472e3290d192a4f70",
        reasoning_prohibitions_sha256:
            "d4593f43990d04e03d4b31164cd84ead7c06e5f9e01d7d711038aae1996a14b1",
        forced_imprint_count: 52,
    },
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cyber_benchmark_profiles_remain_byte_identical_under_general_upgrades() {
    let expected_catalog: Vec<String> = EXPECTED_CYBER_CATALOG_SKILLS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    let mut hash_diffs = Vec::new();
    for expected in CYBER_GOLDEN_SNAPSHOTS {
        let scenario = expected.scenario;
        let tmp = InvarianceTempDir::new(scenario);
        let (profile, assembled) = assemble_cyber_scenario(scenario, tmp.path());

        let profile_json = serde_json::to_string(&profile).expect("serialize ProfileConfig");
        let profile_sha256 = sha256_hex(profile_json.as_bytes());
        if profile_sha256 != expected.profile_sha256 {
            hash_diffs.push(format!("{scenario}: profile_sha256 got={profile_sha256} expected={}", expected.profile_sha256));
        }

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
        if tool_specs_sha256 != expected.tool_specs_sha256 {
            hash_diffs.push(format!("{scenario}: tool_specs_sha256 got={tool_specs_sha256} expected={}", expected.tool_specs_sha256));
        }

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
        if static_prefix_sha256 != expected.static_prefix_sha256 {
            hash_diffs.push(format!("{scenario}: static_prefix_sha256 got={static_prefix_sha256} expected={}", expected.static_prefix_sha256));
        }

        let worker_prefix_sha256 = assembled
            .orchestrator
            .as_ref()
            .map(|o| sha256_hex(o.config().default_static_prefix.as_bytes()));
        if worker_prefix_sha256.as_deref() != expected.worker_prefix_sha256 {
            hash_diffs.push(format!("{scenario}: worker_prefix_sha256 got={worker_prefix_sha256:?} expected={:?}", expected.worker_prefix_sha256));
        }

        let iron_rules_json = serde_json::to_string(&assembled.forced_skill_iron_rules)
            .expect("serialize iron_rules");
        let iron_rules_sha256 = sha256_hex(iron_rules_json.as_bytes());
        if iron_rules_sha256 != expected.iron_rules_sha256 {
            hash_diffs.push(format!("{scenario}: iron_rules_sha256 got={iron_rules_sha256} expected={}", expected.iron_rules_sha256));
        }

        let prohib_json = serde_json::to_string(&assembled.forced_skill_reasoning_prohibitions)
            .expect("serialize prohibitions");
        let prohib_sha256 = sha256_hex(prohib_json.as_bytes());
        if prohib_sha256 != expected.reasoning_prohibitions_sha256 {
            hash_diffs.push(format!("{scenario}: reasoning_prohibitions_sha256 got={prohib_sha256} expected={}", expected.reasoning_prohibitions_sha256));
        }
    }
    assert!(
        hash_diffs.is_empty(),
        "cyber benchmark golden hashes drifted:\n{}",
        hash_diffs.join("\n")
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cyber_radix_mounts_m17_with_zero_frontier_tools_and_disabled_supervisor() {
    let tmp = InvarianceTempDir::new("cyber_radix");
    let (profile, assembled) = assemble_cyber_scenario("cyber-radix", tmp.path());

    assert_eq!(profile.profile_name, "cyber-radix");
    assert_eq!(profile.scenario.id, "cyber");
    assert_eq!(profile.scenario.driver, qioqio_profiles::DriverKind::Session);
    assert!(!profile.model.harness_hud_enabled);

    let enabled = profile.plugins.effective_enabled();
    assert!(enabled.iter().any(|id| id == "m17_radix_control"));
    assert!(enabled.iter().any(|id| id == "m16_asset_space"));
    assert!(enabled.iter().any(|id| id == "m15_fact_cloud"));
    assert!(!enabled.iter().any(|id| id == "m14_frontier_ledger"));
    assert!(
        !profile.plugins.config.web_research.enabled,
        "cyber-radix must default web_research.enabled = false (fail-closed for strict offline platforms)"
    );

    let m17 = assembled
        .radix_control
        .as_ref()
        .expect("cyber-radix must mount m17_radix_control");
    assert_eq!(
        m17.config().extractor_mode,
        qioqio_plugins::m17_radix_control::ExtractorMode::Cyber
    );
    assert!(
        m17.has_fact_recall(),
        "cyber-radix must wire m15_fact_cloud into m17_radix_control as FactRecallProvider"
    );
    assert!(
        m17.has_asset_sync(),
        "cyber-radix must wire m16_asset_space into m17_radix_control as AssetSyncProvider"
    );
    assert_eq!(
        profile.plugins.config.m05_context_hygiene.compaction_max_tokens,
        Some(512_000),
        "cyber-radix must cap M05 autocompact threshold at 512k tokens"
    );
    assert_eq!(
        profile.plugins.config.m13_output_compressor.min_spill_bytes,
        24_576,
        "cyber-radix must use 24KB lossless spill valve"
    );
    let eng_cfg =
        crate::policy::telemetry::effective_engine_config_for_profile(&profile, Some("deepseek-flash"));
    assert_eq!(
        eng_cfg.compaction_token_threshold,
        Some(512_000),
        "cyber-radix effective compaction threshold must clamp to compaction_max_tokens=512000"
    );

    assert!(
        profile.model.model_overrides.iter().any(|ov| {
            ov.model_pattern == "*"
                && ov
                    .reasoning_guard
                    .as_ref()
                    .and_then(|g| g.supervisor.as_ref())
                    .and_then(|s| s.enabled)
                    == Some(true)
                && ov
                    .reasoning_guard
                    .as_ref()
                    .and_then(|g| g.effort_downshift.as_ref())
                    .and_then(|d| d.watermark_chars)
                    == Some(12_000)
        }),
        "cyber-radix must enable async reasoning supervisor and adaptive effort downshift"
    );

    let specs = assembled.tool_registry.read().unwrap().all_specs();
    let names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
    for required in [
        "asset_search",
        "asset_write",
        "audited_rg",
        "bash_pty",
        "edit",
        "fact_get",
        "fact_graph",
        "fact_search",
        "glob",
        "ls",
        "mux_session",
        "python_repl",
        "read",
        "skill_load",
        "spawn_subagent",
        "steer_subagent",
        "wait_subagent",
        "write",
    ] {
        assert!(names.contains(required), "cyber-radix must expose {required}");
    }
    for forbidden in [
        "pump_frontier_wave",
        "frontier_upsert",
        "frontier_record_result",
        "frontier_record_evidence",
        "frontier_register_invariant",
        "seed_code_surfaces",
        "browser_research",
        "web_search",
        "web_fetch",
        "todo",
        "update_plan",
        "schedule",
        "screenshot",
    ] {
        assert!(
            !names.contains(forbidden),
            "cyber-radix must not expose {forbidden} by default"
        );
    }

    let m02 = assembled
        .progressive_skills
        .as_ref()
        .expect("cyber-radix must mount m02_progressive_skills");
    let forced_bundle = m02.render_forced_skills_static_bundle(tmp.path(), tmp.path());
    assert_eq!(
        forced_bundle.loaded_skills,
        vec!["cyber-matrix".to_owned()],
        "cyber-radix must force-inject only cyber-matrix body into static prefix"
    );
    assert!(
        forced_bundle
            .prefix_block
            .contains("<forced_skill name=\"cyber-matrix\""),
        "cyber-radix static prefix must include cyber-matrix body"
    );
    assert!(
        !forced_bundle
            .prefix_block
            .contains("<forced_skill name=\"cyber-playbooks\""),
        "cyber-radix must NOT inject cyber-playbooks body into static prefix (imprint_only_skills keeps prefix lean)"
    );
    assert!(
        forced_bundle
            .imprints
            .iter()
            .any(|imp| imp.spec.id == "cyber_radix_stage_asset_checkpoint"),
        "cyber-radix must compile M16 stage milestone imprint from cyber-matrix"
    );
    assert!(
        forced_bundle
            .imprints
            .iter()
            .any(|imp| imp.spec.id == "container_file_read_source_audit"),
        "cyber-radix must passively arm cyber-playbooks domain imprints via imprint_only_skills"
    );
    assert!(
        forced_bundle.imprints.len() >= 40,
        "expected cyber-matrix + cyber-playbooks passive imprints (>=40), got {}",
        forced_bundle.imprints.len()
    );

    let orch = assembled
        .orchestrator
        .as_ref()
        .expect("cyber-radix must mount m11_multi_agent_orchestrator");
    assert_eq!(orch.runtime_options().max_subagent_depth, 1);
    assert_eq!(orch.runtime_options().max_concurrent_child_subagents, 3);

    // With a mock LLM provider, NativeSubagentRuntime is constructed and inherits M17.
    let profiles_dir = resolve_profiles_dir(None);
    let mock_script = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
        "mock",
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "turns": []
        }))
        .unwrap(),
    ));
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
    let radix_profile =
        load_effective_profile(&profiles_dir, None, Some("cyber-radix"), &[], None)
            .expect("load cyber-radix");
    let assembled_with_mock = assemble_plugins_and_tools_with_handles(
        &radix_profile,
        tmp.path(),
        session,
        bb,
        None,
        None,
        exec_reg,
        Some(&mock_script),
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
    .expect("assemble cyber-radix with mock");
    let rt = assembled_with_mock
        .orchestrator
        .as_ref()
        .unwrap()
        .runtime_options()
        .native_runtime
        .as_ref()
        .expect("cyber-radix must build NativeSubagentRuntime when LLM available");
    assert!(
        rt.base_plugins
            .iter()
            .any(|p| p.metadata().id == qioqio_plugins::M17_PLUGIN_ID),
        "m17_radix_control must propagate into NativeSubagentRuntime::base_plugins"
    );
    assert!(
        rt.base_plugins
            .iter()
            .any(|p| p.metadata().id == qioqio_plugins::M15_PLUGIN_ID),
        "m15_fact_cloud must propagate into NativeSubagentRuntime::base_plugins"
    );
    assert!(
        rt.base_plugins
            .iter()
            .any(|p| p.metadata().id == "m16_asset_space"),
        "m16_asset_space must propagate into NativeSubagentRuntime::base_plugins"
    );

    // Explicit opt-in enables web_search + web_fetch on cyber-radix while keeping browser_research disabled.
    let mut web_ov = qioqio_profiles::CliOverrides::default();
    web_ov
        .apply_expr("plugins.config.web_research.enabled=true")
        .unwrap();
    let radix_web =
        load_effective_profile(&profiles_dir, None, Some("cyber-radix"), &[], Some(&web_ov))
            .expect("load cyber-radix with web_research=true");
    assert!(radix_web.plugins.config.web_research.enabled);
    let assembled_web = assemble_plugins_and_tools_with_handles(
        &radix_web,
        tmp.path(),
        Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::new(InMemoryEventLog::new()),
            BudgetLimits::default(),
            Vec::new(),
        )),
        Arc::new(InMemoryBlackboardStore::new()),
        None,
        None,
        Arc::new(ExecutorRegistry::new()),
        None,
        None,
        Vec::new(),
        None,
        Arc::new(StdinHitlApprover),
        false,
        false,
        None,
        None,
        None,
        None,
    )
    .expect("assemble cyber-radix with web_research=true");
    let web_names: BTreeSet<String> = assembled_web
        .tool_registry
        .read()
        .unwrap()
        .all_specs()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(web_names.contains("web_search"), "opt-in cyber-radix must expose web_search");
    assert!(web_names.contains("web_fetch"), "opt-in cyber-radix must expose web_fetch");
    assert!(
        !web_names.contains("browser_research"),
        "opt-in cyber-radix must still keep browser_research disabled"
    );
}
