use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{ExecutorKind, ExecutorKindTag, LlmProvider, SandboxKind};
use qioqio_profiles::{
    AcpTemplate, BlackboardBackend, CliOverrides, NetworkPolicy, ProfileConfig, ProfileError,
    ProfileLoader, ProfileSource, RecommendInput, RecommendationSource, RoleBinding, SafetyLevel,
    TaskRecommender, TopologyKind,
};

use super::common::{MockLlmProvider, MockMode, workspace_profiles_dir};


#[test]
fn four_layer_merge_precedence_and_cli_overrides() {
    let model = ProfileSource::inline(
        "model",
        r#"
profile_name = "m"
[model]
provider = "openai"
default_model = "gpt-5"
temperature = 0.3

[roles.worker]
executor = "native"
model = "gpt-5"
"#,
    );
    let scenario = ProfileSource::inline(
        "scenario",
        r#"
profile_name = "s"
[model]
temperature = 0.1

[sandbox]
kind = "worktree"

[safety.budget]
max_steps = 88
"#,
    );
    let cli_file = ProfileSource::inline(
        "cli_file",
        r#"
[safety.budget]
max_tokens = 123456
"#,
    );
    let mut cli_overrides = CliOverrides {
        max_steps: Some(42),
        disable_scaffolds: Some(true),
        ..Default::default()
    };
    cli_overrides.apply_expr("model.default_model=gpt-5-mini").unwrap();
    cli_overrides
        .apply_expr("roles.worker.model=gpt-5-codex")
        .unwrap();

    let cfg = ProfileLoader::load(
        Some(&model),
        Some(&scenario),
        Some(&cli_file),
        Some(&cli_overrides),
    )
    .expect("4-layer profile should load and validate");

    assert_eq!(cfg.profile_name, "s");
    assert_eq!(cfg.model.provider, "openai");
    assert_eq!(cfg.model.default_model, "gpt-5-mini");
    assert_eq!(cfg.model.temperature, Some(0.1));
    assert_eq!(cfg.sandbox.kind, SandboxKind::GitWorktree);
    assert_eq!(cfg.safety.budget.max_steps, 42);
    assert_eq!(cfg.safety.budget.max_tokens, 123_456);
    assert_eq!(cfg.safety.budget.max_wall_secs, 0);
    assert_eq!(
        cfg.roles.get("worker").and_then(|r| r.model.as_deref()),
        Some("gpt-5-codex")
    );
    assert!(cfg.plugins.disable_scaffolds);
    assert!(
        !cfg.plugins
            .effective_enabled()
            .contains(&"m12_temporary_scaffolds".to_owned())
    );
}

#[test]
fn unset_supports_inline_directive_readd_and_array_subtraction() {
    // Layer 2 unsets temperature, clears all inherited roles while adding custom role,
    // and removes m12_temporary_scaffolds via table-over-array patch.
    let layer2 = ProfileSource::inline(
        "layer2",
        r#"
"$unset" = ["roles", "non_existent.deep.key"]

[model]
temperature = "$unset"

[roles.custom]
executor = "native"
model = "claude-sonnet-4-5"

[plugins.enabled]
"$unset" = ["m12_temporary_scaffolds"]
"$append" = ["m08_clean_critic"]
"#,
    );

    // Layer 3 re-adds temperature and removes m03_deferred_tools via bracket selector.
    let layer3 = ProfileSource::inline(
        "layer3",
        r#"
"$unset" = ["plugins.enabled[m03_deferred_tools]"]

[model]
temperature = 0.45
"#,
    );

    let mut cli = CliOverrides::default();
    cli.apply_expr("plugins.enabled[m01_exact_search]=$unset")
        .unwrap();

    let cfg = ProfileLoader::load(Some(&layer2), Some(&layer3), None, Some(&cli))
        .expect("profile with all $unset variants should succeed");

    assert_eq!(cfg.model.temperature, Some(0.45));
    assert_eq!(cfg.roles.len(), 1);
    assert!(cfg.roles.contains_key("custom"));
    assert!(!cfg.roles.contains_key("planner"));
    assert!(!cfg.roles.contains_key("worker"));

    assert!(!cfg.plugins.enabled.contains(&"m12_temporary_scaffolds".to_owned()));
    assert!(!cfg.plugins.enabled.contains(&"m03_deferred_tools".to_owned()));
    assert!(!cfg.plugins.enabled.contains(&"m01_exact_search".to_owned()));
    assert!(cfg.plugins.enabled.contains(&"m08_clean_critic".to_owned()));
    assert_eq!(
        cfg.plugins
            .enabled
            .iter()
            .filter(|id| id.as_str() == "m08_clean_critic")
            .count(),
        1,
        "array $append must not duplicate existing entries"
    );
}

#[test]
fn unset_errors_on_malformed_paths_and_invalid_array_patches() {
    for bad in [
        r#""$unset" = """#,
        r#""$unset" = ["a..b"]"#,
        r#""$unset" = [".leading"]"#,
        r#""$unset" = ["trailing."]"#,
        r#""$unset" = ["plugins.enabled["]"#,
        r#""$unset" = ["plugins.enabled[]"]"#,
        r#""$unset" = [123]"#,
        r#"
[plugins.enabled]
"$unset" = ["m01_exact_search"]
extra_bad_key = true
"#,
    ] {
        let src = ProfileSource::inline("bad", bad);
        let err = ProfileLoader::load(Some(&src), None, None, None).unwrap_err();
        assert!(
            matches!(err, ProfileError::InvalidUnset { .. }),
            "expected InvalidUnset for `{bad}`, got {err:?}"
        );
    }
}

#[test]
fn role_binding_acp_template_resolution_and_sandbox_budget_conversion() {
    let templates = AcpTemplate::builtin_presets();
    let mut env = BTreeMap::new();
    env.insert("ANTHROPIC_API_KEY".to_owned(), "custom-override".to_owned());
    env.insert("QIOQIO_AGENT_ID".to_owned(), "ext-1".to_owned());

    let binding = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some("claude_code".to_owned()),
        env,
        ..Default::default()
    };

    let resolved = binding.resolve_acp(&templates).unwrap();
    assert_eq!(resolved.acp_command.as_deref(), Some("npx"));
    assert_eq!(
        resolved.effective_acp_args(),
        &[
            "-y".to_owned(),
            "@agentclientprotocol/claude-agent-acp".to_owned()
        ]
    );
    assert_eq!(
        resolved.acp_args,
        Some(vec![
            "-y".to_owned(),
            "@agentclientprotocol/claude-agent-acp".to_owned()
        ])
    );
    assert_eq!(
        resolved.env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("custom-override")
    );
    assert_eq!(
        resolved.env.get("QIOQIO_AGENT_ID").map(String::as_str),
        Some("ext-1")
    );

    let kind = binding.to_executor_kind(&templates).unwrap();
    assert_eq!(
        kind,
        ExecutorKind::Acp {
            adapter: "claude-agent-acp".to_owned()
        }
    );

    let cfg = ProfileConfig::default();
    let spec = cfg.sandbox.to_sandbox_spec("/tmp/ws");
    assert_eq!(spec.kind, SandboxKind::Local);
    assert_eq!(spec.workspace_root, PathBuf::from("/tmp/ws"));
    assert_eq!(spec.writable_paths, vec![PathBuf::from("/tmp/ws")]);

    let limits = cfg.safety.budget.to_budget_limits();
    assert_eq!(limits.max_steps, 64);
    assert_eq!(limits.max_tokens, 500_000);
    assert_eq!(limits.max_wall_secs, 0);
}

#[test]
fn validation_rejects_all_unsafe_and_invalid_configurations() {
    let cases: Vec<(&str, &str)> = vec![
        (
            "empty default_model",
            r#"
[model]
default_model = "   "
"#,
        ),
        (
            "debate rounds > 2",
            r#"
[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 3
"#,
        ),
        (
            "unknown plugin id",
            r#"
[plugins]
enabled = ["m99_nonexistent"]
"#,
        ),
        (
            "zero stop retries with verifier enabled",
            r#"
[plugins]
max_stop_retries = 0
enabled = ["m07_deterministic_verifier"]
"#,
        ),
        (
            "invalid ipv4 cidr prefix",
            r#"
[safety]
allowed_cidrs = ["10.0.0.1/33"]
"#,
        ),
        (
            "invalid ipv6 cidr prefix",
            r#"
[safety]
allowed_cidrs = ["fd00::1/129"]
"#,
        ),
        (
            "forbid_docker_sock false",
            r#"
[sandbox]
forbid_docker_sock = false
"#,
        ),
        (
            "docker.sock in writable_paths",
            r#"
[sandbox]
writable_paths = ["/var/run/docker.sock"]
"#,
        ),
        (
            "docker.sock in safety.allowed_paths",
            r#"
[safety]
allowed_paths = ["/var/run/docker.sock"]
"#,
        ),
        (
            "docker sandbox missing image",
            r#"
[sandbox]
kind = "docker"
"#,
        ),
        (
            "fail_closed forbids unrestricted network",
            r#"
[safety]
fail_closed = true
network_mode = "unrestricted"
"#,
        ),
        (
            "fail_closed network_allowed requires whitelist",
            r#"
[sandbox]
network_allowed = true
[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = []
allowed_domains = []
"#,
        ),
        (
            "acp role missing command",
            r#"
[roles.bad_acp]
executor = "acp"
"#,
        ),
        (
            "acp role unknown template",
            r#"
[roles.bad_tpl]
executor = "acp"
acp_template = "does_not_exist"
"#,
        ),
    ];

    for (label, toml_str) in cases {
        let src = ProfileSource::inline(label, toml_str);
        let err = ProfileLoader::load(Some(&src), None, None, None)
            .expect_err(&format!("case '{label}' should fail validation"));
        assert!(
            matches!(err, ProfileError::Validation { .. }),
            "case '{label}' expected ProfileError::Validation, got {err:?}"
        );
    }

    // Valid IPv6 + IPv4 CIDRs and scoped whitelist should succeed.
    let valid_cidr = ProfileSource::inline(
        "valid_cidr",
        r#"
[sandbox]
network_allowed = true
[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.0.0.0/8", "fd00::/64"]
"#,
    );
    let cfg = ProfileLoader::load(Some(&valid_cidr), None, None, None).unwrap();
    assert_eq!(cfg.safety.network_mode, NetworkPolicy::ScopedWhitelist);
}

#[test]
fn recommender_deterministic_covers_all_four_scenarios_bilingually() {
    let cases = vec![
        (
            RecommendInput {
                task_text: "Implement hashline edit in crates/tools and run cargo test".to_owned(),
                has_tests: Some(true),
                has_git: Some(true),
                ..Default::default()
            },
            "software-dev",
            SandboxKind::GitWorktree,
            SafetyLevel::Standard,
        ),
        (
            RecommendInput {
                task_text: "实现新模块功能并补充单元测试".to_owned(),
                has_tests: Some(true),
                has_git: Some(false),
                ..Default::default()
            },
            "software-dev",
            SandboxKind::Local,
            SafetyLevel::Standard,
        ),
        (
            RecommendInput {
                task_text: "Perform a read-only security code audit across all workspace crates"
                    .to_owned(),
                explicit_read_only: Some(true),
                repo_file_count: Some(80),
                ..Default::default()
            },
            "code-audit",
            SandboxKind::Local,
            SafetyLevel::Elevated,
        ),
        (
            RecommendInput {
                task_text: "对整个仓库做只读代码审计与安全检查".to_owned(),
                explicit_read_only: Some(true),
                ..Default::default()
            },
            "code-audit",
            SandboxKind::Local,
            SafetyLevel::Elevated,
        ),
        (
            RecommendInput {
                task_text: "Run authorized pentest against CTF target in 10.10.0.0/24 and verify PoC"
                    .to_owned(),
                target_scope_provided: Some(true),
                ..Default::default()
            },
            "cyber",
            SandboxKind::Docker,
            SafetyLevel::Strict,
        ),
        (
            RecommendInput {
                task_text: "针对 CTF 靶场执行授权渗透测试并输出漏洞利用 PoC".to_owned(),
                target_scope_provided: Some(true),
                ..Default::default()
            },
            "cyber",
            SandboxKind::Docker,
            SafetyLevel::Strict,
        ),
        (
            RecommendInput {
                task_text: "Draft an architecture RFC proposal comparing three designs".to_owned(),
                requested_agents: Some(3),
                ..Default::default()
            },
            "general-collab-proposal",
            SandboxKind::Local,
            SafetyLevel::Standard,
        ),
        (
            RecommendInput {
                task_text: "多 Agent 协作讨论架构技术方案并对比优缺点".to_owned(),
                requested_agents: Some(3),
                ..Default::default()
            },
            "general-collab-proposal",
            SandboxKind::Local,
            SafetyLevel::Standard,
        ),
    ];

    for (input, expected_scenario, expected_sandbox, expected_safety) in cases {
        let rec = TaskRecommender::recommend_deterministic(&input);
        assert!(rec.diagnostics.is_valid());
        assert_eq!(rec.scenario_profile, expected_scenario, "input: {}", input.task_text);
        assert_eq!(rec.sandbox_kind, expected_sandbox, "input: {}", input.task_text);
        assert_eq!(rec.safety_level, expected_safety, "input: {}", input.task_text);
        assert_eq!(rec.source, RecommendationSource::DeterministicRules);
        assert!(!rec.recommended_plugins.is_empty());
    }
}

#[tokio::test]
async fn recommender_llm_mode_parses_raw_fenced_and_falls_back_safely() {
    let input = RecommendInput::new("Audit crates/core for safety issues");

    // 1. Raw JSON
    let raw_provider = Arc::new(MockLlmProvider {
        mode: MockMode::ReturnText(
            r#"{
  "verifiability": 0.72,
  "breadth_parallelism": 0.80,
  "write_coupling": 0.10,
  "side_effect_risk": 0.48,
  "scenario_profile": "code-audit",
  "topology": "blackboard_swarm",
  "sandbox_kind": "local",
  "safety_level": "elevated",
  "rationale": "Read-only parallel audit"
}"#
            .to_owned(),
        ),
    });
    let rec = TaskRecommender::recommend_with_llm(&input, raw_provider, "claude-3-5-haiku").await;
    assert_eq!(rec.scenario_profile, "code-audit");
    assert_eq!(rec.topology, TopologyKind::BlackboardSwarm);
    assert_eq!(rec.safety_level, SafetyLevel::Elevated);
    assert_eq!(
        rec.source,
        RecommendationSource::LlmClassified {
            model: "claude-3-5-haiku".to_owned()
        }
    );

    // 2. Markdown fenced JSON
    let fenced_provider = Arc::new(MockLlmProvider {
        mode: MockMode::ReturnText(
            "```json\n{\"verifiability\":0.85,\"breadth_parallelism\":0.3,\"write_coupling\":0.6,\"side_effect_risk\":0.2,\"scenario_profile\":\"software-dev\",\"topology\":\"single\",\"sandbox_kind\":\"worktree\",\"safety_level\":\"standard\",\"rationale\":\"Dev task\"}\n```"
                .to_owned(),
        ),
    });
    let rec_fenced =
        TaskRecommender::recommend_with_llm(&input, fenced_provider, "gpt-4o-mini").await;
    assert_eq!(rec_fenced.scenario_profile, "software-dev");
    assert_eq!(rec_fenced.sandbox_kind, SandboxKind::GitWorktree);
    assert!(matches!(
        rec_fenced.source,
        RecommendationSource::LlmClassified { .. }
    ));

    // 3. Fallback cases: provider error, timeout, malformed JSON, out-of-range float, bad scenario
    let fallback_providers: Vec<(&str, Arc<dyn LlmProvider>, Duration)> = vec![
        (
            "provider error",
            Arc::new(MockLlmProvider {
                mode: MockMode::ReturnError("rate limit".to_owned()),
            }),
            Duration::from_secs(1),
        ),
        (
            "timeout",
            Arc::new(MockLlmProvider {
                mode: MockMode::SleepMs(150),
            }),
            Duration::from_millis(15),
        ),
        (
            "malformed json",
            Arc::new(MockLlmProvider {
                mode: MockMode::ReturnText("not json at all".to_owned()),
            }),
            Duration::from_secs(1),
        ),
        (
            "out of range float",
            Arc::new(MockLlmProvider {
                mode: MockMode::ReturnText(
                    r#"{"verifiability":1.5,"breadth_parallelism":0.2,"write_coupling":0.2,"side_effect_risk":0.2,"scenario_profile":"code-audit","topology":"single","sandbox_kind":"local","safety_level":"standard"}"#
                        .to_owned(),
                ),
            }),
            Duration::from_secs(1),
        ),
        (
            "unknown scenario",
            Arc::new(MockLlmProvider {
                mode: MockMode::ReturnText(
                    r#"{"verifiability":0.5,"breadth_parallelism":0.2,"write_coupling":0.2,"side_effect_risk":0.2,"scenario_profile":"unknown-scenario","topology":"single","sandbox_kind":"local","safety_level":"standard"}"#
                        .to_owned(),
                ),
            }),
            Duration::from_secs(1),
        ),
    ];

    for (label, provider, timeout) in fallback_providers {
        let rec_fb =
            TaskRecommender::recommend_with_llm_timeout(&input, provider, "haiku", timeout).await;
        assert!(
            matches!(rec_fb.source, RecommendationSource::LlmFallbackToRules { .. }),
            "case '{label}' should fall back to rules, got {:?}",
            rec_fb.source
        );
        assert_eq!(rec_fb.scenario_profile, "code-audit");
        assert!(rec_fb.diagnostics.is_valid());
    }
}

#[test]
fn discover_parse_and_validate_every_toml_under_profiles_and_all_combinations() {
    let profiles_dir = workspace_profiles_dir();
    let (models, scenarios) = ProfileLoader::discover_profiles(&profiles_dir)
        .expect("discover_profiles should succeed");

    // Also recursively verify there are no stray .toml files outside models/ and scenarios/.
    let mut all_discovered = Vec::new();
    fn walk_toml(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk_toml(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                out.push(path);
            }
        }
    }
    walk_toml(&profiles_dir, &mut all_discovered);
    all_discovered.sort();

    let overlays_dir = profiles_dir.join("overlays");
    let mut overlay_tomls = Vec::new();
    if overlays_dir.is_dir() {
        walk_toml(&overlays_dir, &mut overlay_tomls);
        overlay_tomls.sort();
    }

    assert_eq!(models.len(), 3, "expected 3 model TOMLs, got {models:?}");
    assert_eq!(
        scenarios.len(),
        15,
        "expected 15 scenario TOMLs, got {scenarios:?}"
    );
    assert_eq!(
        all_discovered.len(),
        models.len() + scenarios.len() + overlay_tomls.len(),
        "every .toml under profiles/ must be in models/, scenarios/, or overlays/"
    );

    // 1. Validate every model TOML standalone.
    for model_path in &models {
        let src = ProfileSource::file(model_path);
        let cfg = ProfileLoader::load(Some(&src), None, None, None)
            .unwrap_or_else(|e| panic!("model {} failed: {e}", model_path.display()));
        assert!(!cfg.model.default_model.is_empty());
    }

    // 2. Validate every scenario TOML standalone.
    for scenario_path in &scenarios {
        let src = ProfileSource::file(scenario_path);
        let cfg = ProfileLoader::load(None, Some(&src), None, None)
            .unwrap_or_else(|e| panic!("scenario {} failed: {e}", scenario_path.display()));
        assert!(!cfg.scenario.id.is_empty());
    }

    // Validate zero-day-audit.toml specifics explicitly.
    let zda_path = profiles_dir.join("scenarios/zero-day-audit.toml");
    let zda_src = ProfileSource::file(&zda_path);
    let zda_cfg = ProfileLoader::load(None, Some(&zda_src), None, None)
        .expect("zero-day-audit.toml must load and validate");
    assert_eq!(zda_cfg.scenario.id, "zero-day-audit");
    assert!(!zda_cfg.sandbox.read_only_rootfs);
    assert!(zda_cfg.sandbox.network_allowed);
    assert_eq!(zda_cfg.sandbox.mode, "guard");
    assert_eq!(
        zda_cfg.plugins.config.m15_fact_cloud.curator_mode,
        qioqio_profiles::schema::plugins::FactCuratorMode::OnStopAsync
    );
    assert!(!zda_cfg.plugins.config.m15_fact_cloud.allow_agent_writes);
    let zda_m17 = zda_cfg
        .plugins
        .config
        .m17_radix_control
        .as_ref()
        .expect("m17_radix_control config must be present in zero-day-audit.toml");
    assert_eq!(
        zda_m17.objective_mode,
        qioqio_profiles::schema::plugins::RadixObjectiveMode::Coverage
    );
    assert_eq!(zda_m17.target_goals, 0);
    assert_eq!(zda_m17.max_compactions_before_yield, 4);

    // 3. Validate all Model x Scenario combinations + CLI overrides.
    let cli = CliOverrides {
        disable_scaffolds: Some(true),
        max_steps: Some(50),
        ..Default::default()
    };

    for model_path in &models {
        let m_src = ProfileSource::file(model_path);
        for scenario_path in &scenarios {
            let s_src = ProfileSource::file(scenario_path);
            let combined = ProfileLoader::load(Some(&m_src), Some(&s_src), None, None)
                .unwrap_or_else(|e| {
                    panic!(
                        "combination {} + {} failed: {e}",
                        model_path.display(),
                        scenario_path.display()
                    )
                });
            assert!(!combined.plugins.effective_enabled().is_empty());

            let with_cli = ProfileLoader::load(Some(&m_src), Some(&s_src), None, Some(&cli))
                .unwrap_or_else(|e| {
                    panic!(
                        "combination {} + {} + cli failed: {e}",
                        model_path.display(),
                        scenario_path.display()
                    )
                });
            assert_eq!(with_cli.safety.budget.max_steps, 50);
            assert!(
                !with_cli
                    .plugins
                    .effective_enabled()
                    .contains(&"m12_temporary_scaffolds".to_owned())
            );
        }
    }

    // 4. Verify specific scenario invariants using named loader (including cyber & legacy alias).
    let cyber = ProfileLoader::from_profiles_dir(
        &profiles_dir,
        Some("claude"),
        Some("cyber"),
        None,
    )
    .unwrap();
    assert_eq!(cyber.scenario.id, "cyber");
    assert_eq!(cyber.sandbox.kind, SandboxKind::Docker);
    assert!(cyber.sandbox.network_allowed);
    assert!(cyber.sandbox.forbid_docker_sock);
    assert!(cyber.safety.fail_closed);
    assert_eq!(cyber.safety.network_mode, NetworkPolicy::ScopedWhitelist);
    assert!(!cyber.safety.allowed_cidrs.is_empty());
    assert!(!cyber.safety.allowed_domains.is_empty());
    assert_eq!(cyber.scenario.driver, qioqio_profiles::DriverKind::Frontier);
    assert!(
        cyber
            .plugins
            .effective_enabled()
            .contains(&"m14_frontier_ledger".to_owned())
    );
    assert!(
        !cyber
            .plugins
            .effective_enabled()
            .contains(&"m04_state_blackboard".to_owned())
    );
    assert_eq!(
        cyber.plugins.config.m14_frontier_ledger.backend,
        BlackboardBackend::SqliteWal
    );
    assert!(cyber.plugins.config.m14_frontier_ledger.enable_lease_invalidation);
    assert!(cyber.plugins.config.m02_progressive_skills.quarantine_workspace_skills);
    assert_eq!(
        cyber.plugins.config.m02_progressive_skills.force_enable,
        vec!["cyber".to_owned()]
    );
    assert!(cyber.plugins.config.m07_deterministic_verifier.enforce_frontier_completeness);
    assert!(cyber.plugins.config.m11_multi_agent_orchestrator.enable_frontier_pump);
    assert!(cyber.plugins.config.m13_output_compressor.enable_http_dom_strip);
    assert!(cyber.acp_templates.contains_key("claude_code"));
    assert!(cyber.acp_templates.contains_key("pi_agent"));

    for alias in ["pentest-ctf", "ctf", "pentest"] {
        let aliased = ProfileLoader::from_profiles_dir(
            &profiles_dir,
            Some("claude"),
            Some(alias),
            None,
        )
        .unwrap();
        assert_eq!(aliased.scenario.id, "cyber", "alias '{alias}' must resolve to cyber");
        assert_eq!(aliased.sandbox.kind, SandboxKind::Docker);
    }

    let proposal = ProfileLoader::from_profiles_dir(
        &profiles_dir,
        Some("deepseek-gemini"),
        Some("general-collab-proposal"),
        None,
    )
    .unwrap();
    assert_eq!(proposal.scenario.topology, TopologyKind::GroupDebate);
    assert!(proposal.plugins.config.m08_clean_critic.anonymize_author);
    assert!(
        proposal
            .plugins
            .config
            .m08_clean_critic
            .preserve_minority_dissent
    );
    assert!(
        proposal
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .max_debate_rounds
            <= 2
    );
    assert!(proposal.acp_templates.contains_key("gemini_cli"));
    assert!(proposal.acp_templates.contains_key("opencode"));
}

#[test]
fn max_wall_secs_is_disabled_outside_security_benchmark_scenarios() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let profiles_dir = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("profiles");

    for scenario in [
        "minimal",
        "infinity",
        "software-dev",
        "code-audit",
        "general-collab-proposal",
        "deep-research",
        "research-fast",
        "commander",
    ] {
        let cfg = ProfileLoader::from_profiles_dir(&profiles_dir, None, Some(scenario), None)
            .unwrap_or_else(|e| panic!("failed to load non-security scenario '{scenario}': {e}"));
        assert_eq!(
            cfg.safety.budget.max_steps, 0,
            "non-security scenario '{scenario}' must disable max_steps (0)"
        );
        assert_eq!(
            cfg.safety.budget.max_wall_secs, 0,
            "non-security scenario '{scenario}' must disable max_wall_secs (0)"
        );
    }

    for scenario in [
        "cyber",
        "cyber-container",
        "cyber-tsecbench",
        "cyber-session",
        "cyber-radix",
        "cyber-commander",
        "zero-day-audit",
    ] {
        let cfg = ProfileLoader::from_profiles_dir(&profiles_dir, None, Some(scenario), None)
            .unwrap_or_else(|e| panic!("failed to load security bench scenario '{scenario}': {e}"));
        assert!(
            cfg.safety.budget.max_steps > 0,
            "security benchmark scenario '{scenario}' must preserve max_steps > 0"
        );
        assert!(
            cfg.safety.budget.max_wall_secs > 0,
            "security benchmark scenario '{scenario}' must preserve max_wall_secs > 0"
        );
    }

    // Zero values for all three safety.budget limits (`0 = unlimited/disabled`) must pass validation.
    let zero_budget_layer = ProfileSource::inline(
        "zero-budget",
        r#"
[safety.budget]
max_steps = 0
max_tokens = 0
max_wall_secs = 0
"#,
    );
    let zero_cfg = ProfileLoader::load(None, None, Some(&zero_budget_layer), None)
        .expect("zero safety.budget fields must validate cleanly as unlimited");
    assert_eq!(zero_cfg.safety.budget.max_steps, 0);
    assert_eq!(zero_cfg.safety.budget.max_tokens, 0);
    assert_eq!(zero_cfg.safety.budget.max_wall_secs, 0);
}
