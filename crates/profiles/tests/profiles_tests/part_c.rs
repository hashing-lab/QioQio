use std::path::PathBuf;

use qioqio_profiles::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, CliOverrides, FiveLayerSources, ProfileConfig,
    ProfileError, ProfileLoader, ProfileSource, QioqioHome,
};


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

#[test]
fn role_binding_accepts_acp_template_shorthand_and_preserves_explicit_override() {
    // 1. CLI `--set roles.reviewer.executor=acp:antigravity` expands cleanly to
    //    `executor = ExecutorKindTag::Acp`, `acp_template = Some("antigravity")`, resolving to official `agy acp`.
    let mut cli_ov = CliOverrides::default();
    cli_ov
        .apply_expr("roles.reviewer.executor=acp:antigravity")
        .expect("acp:<template> shorthand CLI override must parse");
    let loaded = ProfileLoader::load(None, None, None, Some(&cli_ov))
        .expect("acp:antigravity shorthand must deserialize and validate");
    let reviewer = &loaded.roles["reviewer"];
    assert_eq!(reviewer.executor, qioqio_core::ExecutorKindTag::Acp);
    assert_eq!(reviewer.acp_template.as_deref(), Some("antigravity"));
    let resolved = reviewer.resolve_acp(&loaded.acp_templates).unwrap();
    assert_eq!(resolved.acp_command.as_deref(), Some("agy"));
    assert_eq!(resolved.effective_acp_args(), &["acp".to_owned()]);

    // 2. Explicit `acp_template` overrides shorthand template when both are specified.
    let mut cli_both = CliOverrides::default();
    cli_both
        .apply_expr("roles.reviewer.executor=acp:codex")
        .unwrap();
    cli_both
        .apply_expr("roles.reviewer.acp_template=antigravity")
        .unwrap();
    let loaded_both = ProfileLoader::load(None, None, None, Some(&cli_both)).unwrap();
    assert_eq!(
        loaded_both.roles["reviewer"].acp_template.as_deref(),
        Some("antigravity")
    );

    // 3. Empty template after `acp:` MUST fail cleanly.
    let mut cli_bad = CliOverrides::default();
    cli_bad.apply_expr("roles.reviewer.executor=acp:").unwrap();
    assert!(ProfileLoader::load(None, None, None, Some(&cli_bad)).is_err());

    // 4. `acp:codebuddy` resolves cleanly to official `codebuddy --acp`.
    let mut cli_cb = CliOverrides::default();
    cli_cb
        .apply_expr("roles.worker.executor=acp:codebuddy")
        .expect("acp:codebuddy shorthand must parse");
    let loaded_cb = ProfileLoader::load(None, None, None, Some(&cli_cb))
        .expect("acp:codebuddy must deserialize and validate");
    let worker_cb = &loaded_cb.roles["worker"];
    assert_eq!(worker_cb.executor, qioqio_core::ExecutorKindTag::Acp);
    assert_eq!(worker_cb.acp_template.as_deref(), Some("codebuddy"));
    let resolved_cb = worker_cb.resolve_acp(&loaded_cb.acp_templates).unwrap();
    assert_eq!(resolved_cb.adapter_name.as_deref(), Some("codebuddy-acp"));
    assert_eq!(resolved_cb.acp_command.as_deref(), Some("codebuddy"));
    assert_eq!(resolved_cb.effective_acp_args(), &["--acp".to_owned()]);
}
