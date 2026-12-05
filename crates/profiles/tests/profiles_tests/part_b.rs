use std::sync::Arc;

use qioqio_core::{ExecutorKind, ExecutorKindTag};
use qioqio_profiles::{
    AcpPermissionPolicyConfig, AcpTemplate, CliOverrides, ProfileError, ProfileLoader,
    ProfileSource, RecommendInput, RecommendationSource, RoleBinding, SafetyLevel, TaskRecommender,
    TopologyKind,
};

use super::common::{MockLlmProvider, MockMode, workspace_profiles_dir};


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
fn persistent_session_opts_in_via_role_template_and_toml() {
    let mut templates = AcpTemplate::builtin_presets();

    // 1) Default is strictly opt-out (None -> effective false).
    let plain = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some("pi_agent".to_owned()),
        acp_command: Some("pi-acp".to_owned()),
        ..Default::default()
    };
    let resolved = plain.resolve_acp(&templates).unwrap();
    assert_eq!(resolved.persistent_session, None);
    assert!(!resolved.effective_persistent_session());

    // 2) Template-level default is inherited by roles that do not set it.
    templates.insert(
        "persist_tpl".to_owned(),
        AcpTemplate {
            adapter_name: "persist-acp".to_owned(),
            acp_command: "persist-acp".to_owned(),
            persistent_session: Some(true),
            ..Default::default()
        },
    );
    let inherits = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some("persist_tpl".to_owned()),
        ..Default::default()
    };
    let resolved = inherits.resolve_acp(&templates).unwrap();
    assert_eq!(resolved.persistent_session, Some(true));
    assert!(resolved.effective_persistent_session());

    // 3) Role-level value wins over the template default.
    let overrides = RoleBinding {
        executor: ExecutorKindTag::Acp,
        acp_template: Some("persist_tpl".to_owned()),
        persistent_session: Some(false),
        ..Default::default()
    };
    let resolved = overrides.resolve_acp(&templates).unwrap();
    assert_eq!(resolved.persistent_session, Some(false));
    assert!(!resolved.effective_persistent_session());

    // 4) Both layers parse from TOML overlays.
    let overlay = ProfileSource::inline(
        "persistent_session_overlay",
        r#"
[acp_templates.persist_toml]
adapter_name = "persist-acp"
acp_command = "persist-acp"
persistent_session = true

[roles.tpl_only]
executor = "acp"
acp_template = "persist_toml"

[roles.role_wins]
executor = "acp"
acp_template = "persist_toml"
persistent_session = false
"#,
    );
    let cfg = ProfileLoader::load(Some(&overlay), None, None, None).unwrap();
    let tpl_only = cfg.roles.get("tpl_only").unwrap().resolve_acp(&cfg.acp_templates).unwrap();
    assert!(tpl_only.effective_persistent_session());
    let role_wins = cfg.roles.get("role_wins").unwrap().resolve_acp(&cfg.acp_templates).unwrap();
    assert!(!role_wins.effective_persistent_session());

    // 5) Unknown fields are still rejected (schema stays deny_unknown_fields).
    let bad = ProfileSource::inline(
        "bad_acp_field",
        r#"
[roles.worker]
executor = "acp"
acp_command = "some-acp"
persistent_sessions = true
"#,
    );
    assert!(ProfileLoader::load(Some(&bad), None, None, None).is_err());
}
