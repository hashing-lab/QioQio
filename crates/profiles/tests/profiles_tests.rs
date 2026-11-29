use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, ExecutorKind, ExecutorKindTag, FinishReason, LlmProvider, LlmRequest,
    LlmResponse, SandboxKind, TokenUsage,
};
use qioqio_profiles::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, AcpTemplate, BlackboardBackend, CliOverrides,
    FiveLayerSources, NetworkPolicy, ProfileConfig, ProfileError, ProfileLoader, ProfileSource,
    QioqioHome, RecommendInput, RecommendationSource, RoleBinding, SafetyLevel, TaskRecommender,
    TopologyKind,
};

fn workspace_profiles_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("profiles")
}

struct MockLlmProvider {
    mode: MockMode,
}

enum MockMode {
    ReturnText(String),
    ReturnError(String),
    SleepMs(u64),
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    fn provider_id(&self) -> &str {
        "mock-classifier"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        match &self.mode {
            MockMode::ReturnText(text) => Ok(LlmResponse {
                model: request.model,
                content: text.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 42,
                    output_tokens: 24,
                    ..Default::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            }),
            MockMode::ReturnError(msg) => Err(CoreError::Model(msg.clone())),
            MockMode::SleepMs(ms) => {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
                Ok(LlmResponse {
                    model: request.model,
                    content: "{}".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }
    }
}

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
    assert_eq!(cfg.safety.budget.max_wall_secs, 600);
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
    assert_eq!(limits.max_wall_secs, 600);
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
            "zero budget max_steps",
            r#"
[safety.budget]
max_steps = 0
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
            "pentest-ctf",
            SandboxKind::Docker,
            SafetyLevel::Strict,
        ),
        (
            RecommendInput {
                task_text: "针对 CTF 靶场执行授权渗透测试并输出漏洞利用 PoC".to_owned(),
                target_scope_provided: Some(true),
                ..Default::default()
            },
            "pentest-ctf",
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

    assert_eq!(models.len(), 3, "expected 3 model TOMLs, got {models:?}");
    assert_eq!(
        scenarios.len(),
        4,
        "expected 4 scenario TOMLs, got {scenarios:?}"
    );
    assert_eq!(
        all_discovered.len(),
        models.len() + scenarios.len(),
        "every .toml under profiles/ must be in models/ or scenarios/"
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

    // 3. Validate all 3 x 4 = 12 Model x Scenario combinations + CLI overrides.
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

    // 4. Verify specific scenario invariants using named loader.
    let pentest = ProfileLoader::from_profiles_dir(
        &profiles_dir,
        Some("claude"),
        Some("pentest-ctf"),
        None,
    )
    .unwrap();
    assert_eq!(pentest.sandbox.kind, SandboxKind::Docker);
    assert!(pentest.sandbox.network_allowed);
    assert!(pentest.sandbox.forbid_docker_sock);
    assert!(pentest.safety.fail_closed);
    assert_eq!(pentest.safety.network_mode, NetworkPolicy::ScopedWhitelist);
    assert!(!pentest.safety.allowed_cidrs.is_empty());
    assert!(!pentest.safety.allowed_domains.is_empty());
    assert_eq!(
        pentest.plugins.config.m04_state_blackboard.backend,
        BlackboardBackend::SqliteWal
    );
    assert!(pentest.acp_templates.contains_key("claude_code"));
    assert!(pentest.acp_templates.contains_key("pi_agent"));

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
fn cli_override_errors_missing_profile_generic_cli_and_string_unset() {
    let mut cli = CliOverrides::default();
    assert!(matches!(
        cli.apply_expr("missing_equals").unwrap_err(),
        ProfileError::InvalidOverride { .. }
    ));
    assert!(matches!(
        cli.apply_expr("=value").unwrap_err(),
        ProfileError::InvalidOverride { .. }
    ));
    assert!(matches!(
        cli.apply_expr("plugins.enabled=[unclosed").unwrap_err(),
        ProfileError::InvalidOverride { .. }
    ));

    let err = ProfileLoader::from_profiles_dir(
        workspace_profiles_dir(),
        Some("nonexistent-model"),
        None,
        None,
    )
    .unwrap_err();
    assert!(matches!(err, ProfileError::NotFound(_)));

    // Single-string "$unset" directive + GenericCli role validation
    let ok_src = ProfileSource::inline(
        "generic_cli",
        r#"
"$unset" = "roles.reviewer"

[roles.helper]
executor = "generic_cli"
cli_command = "aider"
cli_args = ["--yes"]
"#,
    );
    let cfg = ProfileLoader::load(Some(&ok_src), None, None, None).unwrap();
    assert!(!cfg.roles.contains_key("reviewer"));
    assert_eq!(
        cfg.roles
            .get("helper")
            .unwrap()
            .to_executor_kind(&cfg.acp_templates)
            .unwrap(),
        ExecutorKind::GenericCli {
            command: "aider".to_owned()
        }
    );

    let bad_cli_role = ProfileSource::inline(
        "bad_cli",
        r#"
[roles.helper]
executor = "generic_cli"
"#,
    );
    assert!(matches!(
        ProfileLoader::load(Some(&bad_cli_role), None, None, None).unwrap_err(),
        ProfileError::Validation { .. }
    ));
}

#[test]
fn unset_option_fields_and_nonempty_collections_stay_none_and_empty() {
    let overlay = ProfileSource::inline(
        "unset_options_and_collections",
        r#"
"$unset" = [
  "plugins.enabled",
  "sandbox.writable_paths",
  "acp_templates",
  "plugins.config.m05_context_hygiene.compaction_message_threshold",
]

[model]
temperature = "$unset"
classifier_model = "$unset"
reasoning_effort = "$unset"
max_tokens = "$unset"
timeout_ms = "$unset"
"#,
    );

    let cfg = ProfileLoader::load(Some(&overlay), None, None, None)
        .expect("unsetting optional fields and default collections should succeed");

    assert_eq!(cfg.model.temperature, None);
    assert_eq!(cfg.model.classifier_model, None);
    assert_eq!(cfg.model.reasoning_effort, None);
    assert_eq!(cfg.model.max_tokens, None);
    assert_eq!(cfg.model.timeout_ms, None);
    assert_eq!(
        cfg.plugins
            .config
            .m05_context_hygiene
            .compaction_message_threshold,
        None
    );

    assert!(cfg.plugins.enabled.is_empty());
    assert!(cfg.sandbox.writable_paths.is_empty());
    assert!(cfg.acp_templates.is_empty());
}

#[test]
fn cli_overrides_preserve_sequential_set_and_unset_ordering() {
    // 1. set followed by $unset -> None
    let mut set_then_unset = CliOverrides::default();
    set_then_unset.apply_expr("roles.planner.model=gpt-5").unwrap();
    set_then_unset
        .apply_expr("roles.planner.model=$unset")
        .unwrap();

    let cfg1 = ProfileLoader::load(None, None, None, Some(&set_then_unset)).unwrap();
    assert_eq!(
        cfg1.roles.get("planner").and_then(|r| r.model.as_deref()),
        None
    );

    // 2. $unset followed by set -> Some("o3")
    let mut unset_then_set = CliOverrides::default();
    unset_then_set.unset("roles.planner.model").unwrap();
    unset_then_set.apply_expr("roles.planner.model=o3").unwrap();

    let cfg2 = ProfileLoader::load(None, None, None, Some(&unset_then_set)).unwrap();
    assert_eq!(
        cfg2.roles.get("planner").and_then(|r| r.model.as_deref()),
        Some("o3")
    );

    // 3. set array then unset element via bracket selector
    let mut set_arr_then_unset_elem = CliOverrides::default();
    set_arr_then_unset_elem
        .apply_expr(r#"plugins.enabled=["m01_exact_search", "m12_temporary_scaffolds"]"#)
        .unwrap();
    set_arr_then_unset_elem
        .apply_expr("plugins.enabled[m12_temporary_scaffolds]=$unset")
        .unwrap();

    let cfg3 = ProfileLoader::load(None, None, None, Some(&set_arr_then_unset_elem)).unwrap();
    assert_eq!(cfg3.plugins.enabled, vec!["m01_exact_search"]);

    // 4. to_toml_table respects sequential ordering as well
    let table1 = set_then_unset.to_toml_table().unwrap();
    assert!(
        table1
            .get("roles")
            .and_then(|v| v.as_table())
            .and_then(|r| r.get("planner"))
            .is_none()
    );
    assert!(table1.contains_key("$unset"));
}

#[test]
fn role_binding_explicit_empty_acp_args_overrides_template() {
    let templates = AcpTemplate::builtin_presets();

    let explicit_empty = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some("claude_code".to_owned()),
        acp_command: Some("custom-claude-acp".to_owned()),
        acp_args: Some(Vec::new()),
        ..Default::default()
    };
    let resolved_empty = explicit_empty.resolve_acp(&templates).unwrap();
    assert_eq!(resolved_empty.acp_args, Some(Vec::new()));
    assert!(resolved_empty.effective_acp_args().is_empty());

    // Via TOML overlay as well
    let overlay = ProfileSource::inline(
        "explicit_empty_acp_args",
        r#"
[roles.custom_ext]
executor = "acp"
acp_template = "claude_code"
acp_command = "custom-claude-acp"
acp_args = []
"#,
    );
    let cfg = ProfileLoader::load(Some(&overlay), None, None, None).unwrap();
    let resolved_from_toml = cfg
        .roles
        .get("custom_ext")
        .unwrap()
        .resolve_acp(&cfg.acp_templates)
        .unwrap();
    assert_eq!(resolved_from_toml.acp_args, Some(Vec::new()));
    assert!(resolved_from_toml.effective_acp_args().is_empty());
}

#[test]
fn validation_rejects_role_temp_negative_rubric_offline_network_and_plus_cidr() {
    let invalid_cases: Vec<(&str, &str)> = vec![
        (
            "role negative temperature",
            r#"
[roles.worker]
executor = "native"
temperature = -5.0
"#,
        ),
        (
            "role too-high temperature",
            r#"
[roles.worker]
executor = "native"
temperature = 2.5
"#,
        ),
        (
            "role NaN temperature",
            r#"
[roles.worker]
executor = "native"
temperature = nan
"#,
        ),
        (
            "negative rubric weight",
            r#"
[plugins.config.m08_clean_critic.rubric_weights]
evidence = -0.1
"#,
        ),
        (
            "NaN rubric weight",
            r#"
[plugins.config.m08_clean_critic.rubric_weights]
evidence = nan
"#,
        ),
        (
            "contradictory offline + network_allowed",
            r#"
[sandbox]
network_allowed = true
[safety]
fail_closed = true
network_mode = "offline"
allowed_cidrs = ["127.0.0.1/32"]
"#,
        ),
        (
            "leading plus in CIDR prefix",
            r#"
[safety]
allowed_cidrs = ["10.0.0.0/+24"]
"#,
        ),
        (
            "empty CIDR prefix",
            r#"
[safety]
allowed_cidrs = ["10.0.0.0/"]
"#,
        ),
    ];

    for (label, toml_str) in invalid_cases {
        let src = ProfileSource::inline(label, toml_str);
        let err = ProfileLoader::load(Some(&src), None, None, None)
            .expect_err(&format!("case '{label}' should fail validation"));
        assert!(
            matches!(err, ProfileError::Validation { .. }),
            "case '{label}' expected ProfileError::Validation, got {err:?}"
        );
    }
}

#[tokio::test]
async fn recommender_extracts_fenced_json_with_braces_in_surrounding_prose() {
    let input = RecommendInput::new("Audit crates/core for safety issues");
    let provider = Arc::new(MockLlmProvider {
        mode: MockMode::ReturnText(
            "Analysis {meta}:\n```text\nignore this block\n```\n```json\n{\"verifiability\":0.75,\"breadth_parallelism\":0.85,\"write_coupling\":0.10,\"side_effect_risk\":0.45,\"scenario_profile\":\"code-audit\",\"topology\":\"blackboard_swarm\",\"sandbox_kind\":\"local\",\"safety_level\":\"elevated\",\"rationale\":\"Fenced with prose braces\"}\n```\nNote: {end}"
                .to_owned(),
        ),
    });

    let rec = TaskRecommender::recommend_with_llm(&input, provider, "haiku").await;
    assert_eq!(rec.scenario_profile, "code-audit");
    assert_eq!(rec.topology, TopologyKind::BlackboardSwarm);
    assert_eq!(rec.safety_level, SafetyLevel::Elevated);
    assert_eq!(
        rec.source,
        RecommendationSource::LlmClassified {
            model: "haiku".to_owned()
        }
    );
}

#[test]
fn missing_base_array_patch_validates_unset_type() {
    let bad_missing_patch = ProfileSource::inline(
        "bad_missing_array_patch",
        r#"
[nonexistent_array]
"$unset" = 123
"#,
    );
    let err = ProfileLoader::load(Some(&bad_missing_patch), None, None, None).unwrap_err();
    assert!(
        matches!(err, ProfileError::InvalidUnset { .. }),
        "expected InvalidUnset for malformed missing-base array patch, got {err:?}"
    );

    // Valid "$unset" on a missing key remains a clean no-op without creating an empty array.
    let ok_missing_patch = ProfileSource::inline(
        "ok_missing_array_patch",
        r#"
[roles.worker.cli_args]
"$unset" = ["unused"]
"#,
    );
    let table = ProfileLoader::load_merged_table(Some(&ok_missing_patch), None, None, None)
        .expect("valid $unset on missing array should succeed");
    assert!(
        table
            .get("roles")
            .and_then(|v| v.as_table())
            .and_then(|r| r.get("worker"))
            .and_then(|v| v.as_table())
            .and_then(|w| w.get("cli_args"))
            .is_none()
    );
}

#[test]
fn acp_permission_policy_variants_inheritance_override_unset_and_deny_unknown_fields() {
    let cases = [
        ("approve_safe_only", AcpPermissionPolicyConfig::ApproveSafeOnly),
        (
            "approve_blackboard_and_workspace",
            AcpPermissionPolicyConfig::ApproveBlackboardAndWorkspace,
        ),
        ("delegate_hitl", AcpPermissionPolicyConfig::DelegateHitl),
        ("deny_all", AcpPermissionPolicyConfig::DenyAll),
    ];

    for (raw, expected) in cases {
        let src = ProfileSource::inline(
            format!("acp_policy_{raw}"),
            format!(
                r#"
[acp_templates.custom_tpl]
adapter_name = "custom-acp"
acp_command = "custom-acp"
acp_permission_policy = "{raw}"

[roles.worker]
executor = "acp"
acp_template = "custom_tpl"

[roles.reviewer]
executor = "acp"
acp_command = "rev-acp"
acp_permission_policy = "{raw}"
"#
            ),
        );
        let cfg = ProfileLoader::load(Some(&src), None, None, None).unwrap();
        let tpl = cfg.acp_templates.get("custom_tpl").unwrap();
        assert_eq!(tpl.acp_permission_policy, Some(expected));

        let worker = cfg.roles.get("worker").unwrap();
        assert_eq!(worker.acp_permission_policy, None);
        assert_eq!(
            worker.effective_acp_permission_policy(),
            AcpPermissionPolicyConfig::ApproveSafeOnly
        );
        let worker_resolved = worker.resolve_acp(&cfg.acp_templates).unwrap();
        assert_eq!(worker_resolved.acp_permission_policy, Some(expected));
        assert_eq!(worker_resolved.effective_acp_permission_policy(), expected);

        let reviewer = cfg.roles.get("reviewer").unwrap();
        assert_eq!(reviewer.acp_permission_policy, Some(expected));
        assert_eq!(reviewer.effective_acp_permission_policy(), expected);
    }

    // Role overrides template, and $unset reverts role back to None so template applies again
    let base_overlay = ProfileSource::inline(
        "acp_policy_override",
        r#"
[acp_templates.pi_agent]
acp_permission_policy = "approve_safe_only"

[roles.worker]
executor = "acp"
acp_template = "pi_agent"
acp_permission_policy = "delegate_hitl"
"#,
    );
    let cfg_override = ProfileLoader::load(Some(&base_overlay), None, None, None).unwrap();
    let worker_override = cfg_override
        .roles
        .get("worker")
        .unwrap()
        .resolve_acp(&cfg_override.acp_templates)
        .unwrap();
    assert_eq!(
        worker_override.acp_permission_policy,
        Some(AcpPermissionPolicyConfig::DelegateHitl)
    );
    assert_eq!(
        worker_override.effective_acp_permission_policy(),
        AcpPermissionPolicyConfig::DelegateHitl
    );

    let mut unset_override = CliOverrides::default();
    unset_override
        .unset("roles.worker.acp_permission_policy")
        .unwrap();
    let cfg_unset =
        ProfileLoader::load(Some(&base_overlay), None, None, Some(&unset_override)).unwrap();
    let raw_worker_unset = cfg_unset.roles.get("worker").unwrap();
    assert_eq!(raw_worker_unset.acp_permission_policy, None);
    let resolved_worker_unset = raw_worker_unset
        .resolve_acp(&cfg_unset.acp_templates)
        .unwrap();
    assert_eq!(
        resolved_worker_unset.acp_permission_policy,
        Some(AcpPermissionPolicyConfig::ApproveSafeOnly)
    );

    // Invalid policy string and unknown fields are rejected (deny_unknown_fields)
    let bad_variant = ProfileSource::inline(
        "bad_acp_policy_variant",
        r#"
[roles.worker]
executor = "acp"
acp_command = "mock"
acp_permission_policy = "approve_all"
"#,
    );
    assert!(ProfileLoader::load(Some(&bad_variant), None, None, None).is_err());

    let unknown_role_field = ProfileSource::inline(
        "unknown_role_field",
        r#"
[roles.worker]
executor = "acp"
acp_command = "mock"
acp_permission_unknown = true
"#,
    );
    assert!(ProfileLoader::load(Some(&unknown_role_field), None, None, None).is_err());

    let unknown_tpl_field = ProfileSource::inline(
        "unknown_tpl_field",
        r#"
[acp_templates.pi_agent]
acp_permission_unknown = true
"#,
    );
    assert!(ProfileLoader::load(Some(&unknown_tpl_field), None, None, None).is_err());
}

#[test]
fn m04_auto_project_layers_validation_accepts_known_and_rejects_bogus() {
    let valid = ProfileSource::inline(
        "bb_layers_ok",
        r#"
[plugins.config.m04_state_blackboard]
auto_project_layers = ["Core", "working", "ARCHIVE"]
"#,
    );
    let cfg = ProfileLoader::load(Some(&valid), None, None, None)
        .expect("case-insensitive core/working/archive layers should validate");
    assert_eq!(
        cfg.plugins.config.m04_state_blackboard.auto_project_layers,
        vec!["Core", "working", "ARCHIVE"]
    );

    let empty = ProfileSource::inline(
        "bb_layers_empty",
        r#"
[plugins.config.m04_state_blackboard]
auto_project_layers = []
"#,
    );
    let cfg_empty = ProfileLoader::load(Some(&empty), None, None, None)
        .expect("empty auto_project_layers should validate");
    assert!(
        cfg_empty
            .plugins
            .config
            .m04_state_blackboard
            .auto_project_layers
            .is_empty()
    );

    let bogus = ProfileSource::inline(
        "bb_layers_bad",
        r#"
[plugins.config.m04_state_blackboard]
auto_project_layers = ["core", "bogus"]
"#,
    );
    let err = ProfileLoader::load(Some(&bogus), None, None, None).unwrap_err();
    assert!(
        matches!(err, ProfileError::Validation { ref field, .. } if field.contains("auto_project_layers")),
        "expected Validation error on auto_project_layers, got {err:?}"
    );
}

#[test]
fn acp_mcp_injection_mode_defaults_inheritance_and_override() {
    let base = ProfileConfig::default();
    assert_eq!(
        base.acp_templates["pi_agent"].mcp_injection_mode,
        Some(AcpMcpInjectionMode::Both)
    );
    assert_eq!(base.acp_templates["claude_code"].mcp_injection_mode, None);

    let loaded_core = ProfileLoader::load(None, None, None, None).unwrap();
    assert_eq!(
        loaded_core.acp_templates["pi_agent"].mcp_injection_mode,
        Some(AcpMcpInjectionMode::Both)
    );

    let overlay = ProfileSource::inline(
        "mcp_mode_inherit_and_override",
        r#"
[roles.pi_worker]
executor = "acp"
acp_template = "pi_agent"

[roles.pi_json_only]
executor = "acp"
acp_template = "pi_agent"
mcp_injection_mode = "pi_mcp_json"
"#,
    );
    let cfg = ProfileLoader::load(Some(&overlay), None, None, None).unwrap();
    let inherited = cfg.roles["pi_worker"].resolve_acp(&cfg.acp_templates).unwrap();
    assert_eq!(inherited.effective_mcp_injection_mode(), AcpMcpInjectionMode::Both);

    let overridden = cfg.roles["pi_json_only"].resolve_acp(&cfg.acp_templates).unwrap();
    assert_eq!(
        overridden.effective_mcp_injection_mode(),
        AcpMcpInjectionMode::PiMcpJson
    );

    let bad_mode = ProfileSource::inline(
        "bad_mcp_injection_mode",
        r#"
[roles.worker]
executor = "acp"
acp_command = "pi-acp"
mcp_injection_mode = "invalid_mode"
"#,
    );
    assert!(ProfileLoader::load(Some(&bad_mode), None, None, None).is_err());
}

#[test]
fn parses_approve_safe_and_blackboard_acp_permission_policy() {
    let ov = ProfileSource::inline(
        "acp_ro_bb",
        r#"
[sandbox]
kind = "local"
writable_paths = []

[roles.reviewer]
executor = "acp"
acp_command = "mock-acp"
acp_permission_policy = "approve_safe_and_blackboard"
"#,
    );
    let cfg = ProfileLoader::load(Some(&ov), None, None, None).unwrap();
    let resolved = cfg.roles["reviewer"].resolve_acp(&cfg.acp_templates).unwrap();
    assert_eq!(
        resolved.effective_acp_permission_policy(),
        AcpPermissionPolicyConfig::ApproveSafeAndBlackboard
    );
}

#[test]
fn qioqio_home_resolution_precedence() {
    use std::ffi::OsStr;

    let explicit = PathBuf::from("/custom/override");
    assert_eq!(
        QioqioHome::resolve_with(
            Some(&explicit),
            Some(OsStr::new("/env/qioqio")),
            Some(OsStr::new("/home/alice")),
            Some(OsStr::new("C:\\Users\\alice")),
        ),
        explicit
    );

    assert_eq!(
        QioqioHome::resolve_with(
            None,
            Some(OsStr::new("/env/qioqio")),
            Some(OsStr::new("/home/alice")),
            Some(OsStr::new("C:\\Users\\alice")),
        ),
        PathBuf::from("/env/qioqio")
    );

    assert_eq!(
        QioqioHome::resolve_with(
            None,
            Some(OsStr::new("   ")),
            Some(OsStr::new("/home/alice")),
            Some(OsStr::new("C:\\Users\\alice")),
        ),
        PathBuf::from("/home/alice/.qioqio")
    );

    assert_eq!(
        QioqioHome::resolve_with(
            None,
            None,
            None,
            Some(OsStr::new("C:\\Users\\alice")),
        ),
        PathBuf::from("C:\\Users\\alice/.qioqio")
    );

    let home = PathBuf::from("/tmp/qioqio_home");
    assert_eq!(
        QioqioHome::config_path(&home),
        PathBuf::from("/tmp/qioqio_home/config.toml")
    );
    assert_eq!(
        QioqioHome::credentials_path(&home),
        PathBuf::from("/tmp/qioqio_home/credentials.toml")
    );
}

#[test]
fn five_layer_precedence_and_user_aux_extraction() {
    let user = ProfileSource::inline(
        "user",
        r#"
[ui]
language = "zh-CN"
default_ui = "tui"

[ux]
bell_on_idle = true
hud_enabled = true
recent_models = ["user-model-a", "user-model-b"]

[auth]
default_provider = "openrouter"
custom_future_flag = true

[model]
default_model = "user-model"

[roles.worker]
model = "user-worker"
"#,
    );
    let model = ProfileSource::inline(
        "model",
        r#"
[model]
default_model = "model-layer"
"#,
    );
    let scenario = ProfileSource::inline(
        "scenario",
        r#"
[model]
default_model = "scenario-layer"
"#,
    );
    let project_compat = ProfileSource::inline(
        "project_compat",
        r#"
[model]
default_model = "project-compat"

[ux]
hud_enabled = false
"#,
    );
    let project_canonical = ProfileSource::inline(
        "project_canonical",
        r#"
[model]
default_model = "project-canonical"
"#,
    );
    let cli_overlay = ProfileSource::inline(
        "cli_overlay",
        r#"
[roles.worker]
model = "cli-overlay-worker"
"#,
    );
    let mut cli_overrides = CliOverrides::default();
    cli_overrides.set("model.default_model", "cli-override-model".into());

    let project_overlays = [project_compat, project_canonical];
    let cli_overlays = [cli_overlay];
    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&scenario),
        project_overlays: &project_overlays,
        cli_overlays: &cli_overlays,
        cli_overrides: Some(&cli_overrides),
    })
    .expect("5-layer profile with [ui]/[ux]/[auth] should load cleanly");

    // Precedence check:
    // CliOverrides > CLI Overlay > Project (.qioqio/profile.toml > .qioqio/config.toml) > Scenario > Model > User > CoreDefaults
    assert_eq!(loaded.profile.model.default_model, "cli-override-model");
    assert_eq!(
        loaded.profile.roles["worker"].model.as_deref(),
        Some("cli-overlay-worker")
    );

    // Verify User < Model < Scenario < Project without CLI layer:
    let no_cli = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&scenario),
        project_overlays: &project_overlays,
        cli_overlays: &[],
        cli_overrides: None,
    })
    .unwrap();
    assert_eq!(no_cli.profile.model.default_model, "project-canonical");

    let no_project = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&scenario),
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: None,
    })
    .unwrap();
    assert_eq!(no_project.profile.model.default_model, "scenario-layer");

    let user_vs_model = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: None,
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: None,
    })
    .unwrap();
    assert_eq!(user_vs_model.profile.model.default_model, "model-layer");

    // UserAuxConfig check (including project override of hud_enabled and future [auth] keys)
    assert_eq!(loaded.user_aux.language.as_deref(), Some("zh-CN"));
    assert_eq!(loaded.user_aux.default_ui.as_deref(), Some("tui"));
    assert_eq!(loaded.user_aux.bell_on_idle, Some(true));
    assert_eq!(loaded.user_aux.hud_enabled, Some(false));
    assert_eq!(
        loaded.user_aux.recent_models,
        vec!["user-model-a", "user-model-b"]
    );
    assert_eq!(
        loaded
            .user_aux
            .auth
            .as_ref()
            .and_then(|t| t.get("default_provider"))
            .and_then(|v| v.as_str()),
        Some("openrouter")
    );
    assert_eq!(
        loaded
            .user_aux
            .auth
            .as_ref()
            .and_then(|t| t.get("custom_future_flag"))
            .and_then(toml::Value::as_bool),
        Some(true)
    );

    // Non-table ui or unknown top-level key MUST still fail deny_unknown_fields
    let bad_non_table_ui = ProfileSource::inline("bad_ui", "ui = 123\n");
    assert!(
        ProfileLoader::load_five_layer(&FiveLayerSources {
            user: Some(&bad_non_table_ui),
            ..Default::default()
        })
        .is_err()
    );

    let unknown_top_level = ProfileSource::inline("bad_top", "[unknown_section]\nfoo = 1\n");
    assert!(
        ProfileLoader::load_five_layer(&FiveLayerSources {
            user: Some(&unknown_top_level),
            ..Default::default()
        })
        .is_err()
    );
}


