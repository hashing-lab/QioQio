//! v0.7.0 `[evolution]` schema: golden default waterline, 5-layer merge, `$unset`,
//! and fail-closed validation for the skill-evolution feedback loop.

use qioqio_profiles::schema::{CurateMode, EvolutionConfig, MIN_CURATE_COOLDOWN_HOURS};
use qioqio_profiles::{
    CORE_DEFAULTS_TOML, CliOverrides, FiveLayerSources, ProfileConfig, ProfileLoader,
    ProfileSource,
};

fn golden_evolution() -> EvolutionConfig {
    EvolutionConfig {
        distill_on_verified_recovery: true,
        min_failed_attempts_for_distill: 2,
        apply_only_between_sessions: true,
        auto_curate_mode: CurateMode::Prompt,
        curate_min_skill_mutations: 10,
        curate_min_sessions_delta: 25,
        curate_cooldown_hours: 72,
        skill_probation_uses: 5,
    }
}

fn load_inline(layers: &[&str]) -> ProfileConfig {
    let sources: Vec<ProfileSource> = layers
        .iter()
        .enumerate()
        .map(|(idx, body)| ProfileSource::inline(format!("layer-{idx}"), *body))
        .collect();
    let refs: Vec<&ProfileSource> = sources.iter().collect();
    let (model, scenario) = match refs.as_slice() {
        [m, s] => (Some(*m), Some(*s)),
        [m] => (Some(*m), None),
        [] => (None, None),
        _ => panic!("at most two inline layers expected"),
    };
    ProfileLoader::load(model, scenario, None, None).expect("profile should load")
}

#[test]
fn evolution_defaults_match_golden_waterline() {
    assert_eq!(EvolutionConfig::default(), golden_evolution());
    assert_eq!(ProfileConfig::default().evolution, golden_evolution());

    // The embedded Layer-1 core defaults carry the exact same `[evolution]` waterline.
    let core_table = toml::from_str::<toml::Table>(CORE_DEFAULTS_TOML).unwrap();
    let evo = core_table["evolution"].as_table().expect("[evolution] in core defaults");
    assert_eq!(evo.len(), 8, "every evolution knob must be spelled out in core defaults");
    assert_eq!(evo["distill_on_verified_recovery"].as_bool(), Some(true));
    assert_eq!(evo["min_failed_attempts_for_distill"].as_integer(), Some(2));
    assert_eq!(evo["apply_only_between_sessions"].as_bool(), Some(true));
    assert_eq!(evo["auto_curate_mode"].as_str(), Some("prompt"));
    assert_eq!(evo["curate_min_skill_mutations"].as_integer(), Some(10));
    assert_eq!(evo["curate_min_sessions_delta"].as_integer(), Some(25));
    assert_eq!(evo["curate_cooldown_hours"].as_integer(), Some(72));
    assert_eq!(evo["skill_probation_uses"].as_integer(), Some(5));
    assert_eq!(MIN_CURATE_COOLDOWN_HOURS, 72);

    // Serializing the default profile emits a parseable, complete `[evolution]` block.
    let text = toml::to_string(&ProfileConfig::default()).unwrap();
    let round: ProfileConfig = tol_round_trip(&text);
    assert_eq!(round.evolution, golden_evolution());
    assert!(text.contains("[evolution]\n"));
    assert_eq!(
        EvolutionConfig::default().curate_cooldown().as_secs(),
        72 * 3600
    );
}

fn tol_round_trip(text: &str) -> ProfileConfig {
    toml::from_str::<ProfileConfig>(text).expect("serialized profile must deserialize")
}

#[test]
fn evolution_block_is_optional_and_backfills_defaults() {
    // Profiles written before v0.7.0 have no `[evolution]` block at all.
    let legacy = load_inline(&[
        "[model]\ndefault_model = \"legacy-model\"\n",
        "[scenario]\nid = \"software-dev\"\n",
    ]);
    assert_eq!(legacy.evolution, golden_evolution());

    // A partial `[evolution]` block only overrides the keys it spells out.
    let partial = load_inline(&[
        "[evolution]\nauto_curate_mode = \"off\"\n",
        "[evolution]\ncurate_cooldown_hours = 168\n",
    ]);
    let mut expected = golden_evolution();
    expected.auto_curate_mode = CurateMode::Off;
    expected.curate_cooldown_hours = 168;
    assert_eq!(partial.evolution, expected);
}

#[test]
fn evolution_five_layer_merge_precedence_and_unset() {
    // CliOverrides > CLI overlay > Project > Scenario > Model > User > Core defaults.
    let user = ProfileSource::inline(
        "user",
        "[evolution]\nmin_failed_attempts_for_distill = 9\nskill_probation_uses = 9\napply_only_between_sessions = false\n",
    );
    let model = ProfileSource::inline(
        "model",
        "[evolution]\nmin_failed_attempts_for_distill = 8\nskill_probation_uses = 8\ncurate_min_skill_mutations = 8\n",
    );
    let scenario = ProfileSource::inline(
        "scenario",
        "[evolution]\nmin_failed_attempts_for_distill = 7\ncurate_min_sessions_delta = 7\n",
    );
    let project = ProfileSource::inline(
        "project",
        "[evolution]\nmin_failed_attempts_for_distill = 6\ncurate_cooldown_hours = 96\n",
    );
    let cli_overlay = ProfileSource::inline(
        "cli_overlay",
        "[evolution]\nmin_failed_attempts_for_distill = 5\nauto_curate_mode = \"daemon_idle\"\n",
    );
    let mut cli_overrides = CliOverrides::default();
    cli_overrides.set("evolution.min_failed_attempts_for_distill", toml::Value::Integer(4));
    cli_overrides.set("evolution.auto_curate_mode", toml::Value::String("off".to_owned()));

    let project_overlays = [project];
    let cli_overlays = [cli_overlay.clone()];
    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&scenario),
        project_overlays: &project_overlays,
        cli_overlays: &cli_overlays,
        cli_overrides: Some(&cli_overrides),
    })
    .expect("5-layer [evolution] merge should load cleanly");

    let evo = loaded.profile.evolution;
    assert_eq!(evo.min_failed_attempts_for_distill, 4, "CliOverrides wins");
    assert_eq!(evo.auto_curate_mode, CurateMode::Off, "CliOverrides wins");
    assert_eq!(evo.curate_cooldown_hours, 96, "project overlay wins over core default");
    assert_eq!(evo.curate_min_sessions_delta, 7, "scenario wins");
    assert_eq!(evo.curate_min_skill_mutations, 8, "model wins");
    assert_eq!(evo.skill_probation_uses, 8, "model layer overrides the user layer");
    assert!(!evo.apply_only_between_sessions, "user layer bool survives when no higher layer sets it");
    assert!(evo.distill_on_verified_recovery, "core default survives");

    // Peeling layers off one by one restores the next-lower value.
    let without_cli = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&scenario),
        project_overlays: &project_overlays,
        cli_overlays: &[],
        cli_overrides: None,
    })
    .unwrap();
    assert_eq!(without_cli.profile.evolution.min_failed_attempts_for_distill, 6);
    assert_eq!(without_cli.profile.evolution.auto_curate_mode, CurateMode::Prompt);

    let without_project = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&scenario),
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: None,
    })
    .unwrap();
    assert_eq!(without_project.profile.evolution.min_failed_attempts_for_distill, 7);
    assert_eq!(without_project.profile.evolution.curate_cooldown_hours, 72);

    // `$unset` on a nested key removes the inherited value; serde `default` backfills
    // the core-default for that single key while sibling overrides stay intact.
    let unset_scenario = ProfileSource::inline(
        "scenario",
        "\"$unset\" = [\"evolution.min_failed_attempts_for_distill\"]\n[evolution]\ncurate_min_sessions_delta = 30\n",
    );
    let unset_loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&unset_scenario),
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: None,
    })
    .expect("$unset of a nested evolution key should load cleanly");
    assert_eq!(
        unset_loaded.profile.evolution.min_failed_attempts_for_distill,
        2,
        "unset restores the golden default"
    );
    assert_eq!(unset_loaded.profile.evolution.curate_min_sessions_delta, 30);
    assert_eq!(unset_loaded.profile.evolution.skill_probation_uses, 8);

    let mut cli_unset = CliOverrides::default();
    cli_unset.unset("evolution.auto_curate_mode").unwrap();
    cli_unset.set("evolution.curate_min_skill_mutations", toml::Value::Integer(3));
    let cli_unset_loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&user),
        model: Some(&model),
        scenario: Some(&cli_overlay),
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: Some(&cli_unset),
    })
    .unwrap();
    assert_eq!(
        cli_unset_loaded.profile.evolution.auto_curate_mode,
        CurateMode::Prompt
    );
    assert_eq!(cli_unset_loaded.profile.evolution.curate_min_skill_mutations, 3);
}

#[test]
fn evolution_rejects_unknown_fields_and_invalid_values() {
    // deny_unknown_fields: a typo'd key fails closed instead of being silently dropped.
    let err = ProfileLoader::load(
        Some(&ProfileSource::inline(
            "model",
            "[evolution]\nmin_failed_attemps_for_distill = 3\n",
        )),
        None,
        None,
        None,
    )
    .expect_err("unknown evolution key must be rejected");
    assert!(err.to_string().contains("evolution"), "{err}");

    let err = ProfileLoader::load(
        Some(&ProfileSource::inline(
            "model",
            "[evolution]\nauto_curate_mode = \"yolo\"\n",
        )),
        None,
        None,
        None,
    )
    .expect_err("unknown curate mode must be rejected");
    assert!(err.to_string().contains("daemon_idle"), "{err}");

    let err = ProfileLoader::load(
        Some(&ProfileSource::inline(
            "model",
            "[evolution]\napply_only_between_sessions = \"yes\"\n",
        )),
        None,
        None,
        None,
    )
    .expect_err("non-bool must be rejected");
    assert!(err.to_string().contains("apply_only_between_sessions"), "{err}");

    // Validation floors: cooldown >= 72h and every counter >= 1.
    for (key, value) in [
        ("curate_cooldown_hours", "24"),
        ("curate_cooldown_hours", "0"),
        ("min_failed_attempts_for_distill", "0"),
        ("curate_min_skill_mutations", "0"),
        ("curate_min_sessions_delta", "0"),
        ("skill_probation_uses", "0"),
    ] {
        let err = ProfileLoader::load(
            Some(&ProfileSource::inline(
                "model",
                format!("[evolution]\n{key} = {value}\n"),
            )),
            None,
            None,
            None,
        )
        .expect_err("validation must reject out-of-floor values");
        assert!(
            err.to_string().contains(key),
            "expected validation error for {key}={value}, got: {err}"
        );
    }

    // Boundary values that sit exactly on the floors are accepted.
    let ok = load_inline(&[
        "[scenario]\nid = \"software-dev\"\n",
        "[evolution]\ncurate_cooldown_hours = 72\nmin_failed_attempts_for_distill = 1\nskill_probation_uses = 1\n",
    ]);
    assert_eq!(ok.evolution.curate_cooldown_hours, 72);
    assert_eq!(ok.evolution.min_failed_attempts_for_distill, 1);
    assert_eq!(ok.evolution.skill_probation_uses, 1);
}

#[test]
fn evolution_serializes_as_serde_and_toml_consistently() {
    for mode in [CurateMode::Off, CurateMode::Prompt, CurateMode::DaemonIdle] {
        let json = serde_json::to_string(&mode).unwrap();
        let back: CurateMode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, mode);
    }
    assert_eq!(serde_json::to_string(&CurateMode::DaemonIdle).unwrap(), "\"daemon_idle\"");
    assert_eq!(serde_json::to_string(&CurateMode::Prompt).unwrap(), "\"prompt\"");

    // `CoreDefaults -> User` 5-layer path with a real file on disk.
    let dir = std::env::temp_dir().join(format!(
        "qioqio_evolution_cfg_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("user.toml");
    std::fs::write(&path, "[evolution]\nskill_probation_uses = 8\n").unwrap();
    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: Some(&ProfileSource::file(path)),
        model: None,
        scenario: None,
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: None,
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(loaded.profile.evolution.skill_probation_uses, 8);
    assert_eq!(loaded.profile.evolution.min_failed_attempts_for_distill, 2);
}
