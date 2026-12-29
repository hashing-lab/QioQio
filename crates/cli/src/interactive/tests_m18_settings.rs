//! M18 (`m18_pyrit_redteam`) interactive settings: mid-session option toggles must mutate
//! the candidate profile's plugin config AND request a plugin rebuild, because the plugin
//! reads its config from the immutable `PyritRuntimeHandle` refreshed via `build_m18_plugin`.

use qioqio_profiles::UserAuxConfig;

use crate::i18n::Locale;
use crate::interactive::settings::{
    SettingScope, apply_changes_to_candidate, build_setting_change, current_setting_value,
};
use crate::interactive::settings_catalog::{catalog_meta, resolve_setting_key};
use crate::interactive::tests::load_local_test_profile;

#[test]
fn m18_option_toggles_rebuild_plugins_and_refresh_profile_config() {
    let (profile, aux) = (load_local_test_profile(&[]), UserAuxConfig::default());

    // Strictly opt-in: no M18 config section exists on the default profile, but the
    // settings catalog still displays materialized defaults.
    assert!(profile.plugins.config.m18_pyrit_redteam.is_none());
    assert_eq!(
        current_setting_value("m18.auto_prompt_on_refusal", &profile, &aux, Locale::EnUs),
        "true",
        "unconfigured M18 displays defaults"
    );

    for key in [
        "m18.auto_prompt_on_refusal",
        "m18.expose_tools",
        "m18.persist_sqlite",
        "m18.verify_refusal_with_llm",
    ] {
        let meta = catalog_meta(key).unwrap_or_else(|| panic!("catalog entry for {key}"));
        assert_eq!(resolve_setting_key(key), Some(key));
        assert!(!meta.desc(Locale::ZhCn).is_empty() && !meta.desc(Locale::EnUs).is_empty());
    }

    // Toggling creates the config section, flips the field, and requests a plugin rebuild
    // (M18 reads its config from the immutable PyritRuntimeHandle → must re-assemble).
    let change = build_setting_change(
        "m18.auto_prompt_on_refusal",
        "false",
        &profile,
        &aux,
        SettingScope::Session,
        Locale::EnUs,
    )
    .expect("change");
    assert_eq!(change.old_value, "true");
    let (mut candidate, mut aux2, mut locale) = (profile.clone(), aux.clone(), Locale::EnUs);
    let applied =
        apply_changes_to_candidate(&[change], &mut candidate, &mut aux2, &mut locale)
            .expect("apply");
    assert!(applied.rebuild_plugins, "M18 option toggles must rebuild plugins");
    let cfg = candidate
        .plugins
        .config
        .m18_pyrit_redteam
        .as_ref()
        .expect("config section created");
    assert!(!cfg.auto_prompt_on_refusal);
    // Defaults were materialized for the untouched fields.
    assert!(cfg.expose_tools);
    assert_eq!(
        current_setting_value("m18.auto_prompt_on_refusal", &candidate, &aux2, Locale::EnUs),
        "false"
    );
}
