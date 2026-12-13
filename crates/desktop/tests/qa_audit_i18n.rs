//! QA audit — i18n & localization (EN/ZH switching parity, key-leak checks, CJK layout).

mod qa_harness;
mod ui_harness;

use gpui_kit::ElementId;
use qioqio_desktop::domain::PresetId;
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::state::PrimaryMode;
use qa_harness::QaCase;
use ui_harness::UiDriver;

fn sub_id(prefix: &str, label: &str) -> ElementId {
    // The prefix is the LOCALIZED page title (`subnav-{title}-{label}`), so zh ids start
    // with `subnav-设置-…`, not `subnav-Settings-…`.
    ElementId::Name(format!("subnav-{prefix}-{label}").into())
}

#[gpui_kit::test]
fn qa_i18n_settings_subtabs_switch_labels_live(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_i18n_settings_subtabs_switch_labels_live");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui.navigate_rail(cx, PrimaryMode::Settings);

    let en_labels = [
        "General",
        "Environment",
        "Security",
        "Network",
        "Workspace",
        "Advanced",
        "About",
    ];
    for label in en_labels {
        assert!(
            ui.exists(cx, sub_id("Settings", label)),
            "EN sub-tab `{label}` must render after switching to English"
        );
    }

    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    ui.render(cx);
    // EN ids must be gone once the locale switches (labels re-key the element ids).
    for label in en_labels {
        assert!(
            !ui.exists(cx, sub_id("Settings", label)),
            "EN sub-tab `{label}` must not remain after switching to Chinese"
        );
    }
    let zh_labels = ["通用", "环境", "安全", "网络", "工作区", "高级", "关于"];
    let mut found = 0;
    for label in zh_labels {
        if ui.exists(cx, sub_id("设置", label)) {
            found += 1;
        }
    }
    assert_eq!(
        found, 7,
        "all 7 ZH settings nav items must render after switching to Chinese (found {found})"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_i18n_zh_subnav_fits_default_window(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_i18n_zh_subnav_fits_default_window");
    // Complements QIOQIO-QA-0003: the overflow is driven by the long EN labels; the
    // shorter ZH labels fit inside 1440x900. Documents the per-language impact.
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    ui.navigate_rail(cx, PrimaryMode::Settings);
    let zh_labels = ["通用", "环境", "安全", "网络", "工作区", "高级", "关于"];
    let mut max_right = 0.0_f32;
    let mut visible = 0;
    for label in zh_labels {
        let id = sub_id("设置", label);
        if ui.exists(cx, id.clone()) {
            let snap = ui.find(cx, id);
            if snap.visible() {
                visible += 1;
            }
            let b = snap.bounds();
            max_right = max_right.max(f32::from(b.origin.x) + f32::from(b.size.width));
        }
    }
    qa_harness::record(
        "qa_i18n_zh_subnav_fit_metrics",
        "NOTE",
        &format!("zh settings nav visible={visible}/7 max_right={max_right:.0}px (viewport 1440)"),
        0,
    );
    assert_eq!(visible, 7, "all 7 ZH settings nav items must be visible at 1440x900");
    assert!(
        max_right <= 1440.0,
        "ZH sub-tab row must fit the viewport, max right {max_right:.0}px"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_i18n_catalog_has_no_key_like_strings(_cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_i18n_catalog_has_no_key_like_strings");
    // Catalog-level leak scan: sample representative UiText keys in both locales and
    // assert the resolved strings look like human copy, not raw identifiers.
    // (A full rendered-surface scan needs a public element-enumeration API — recorded
    // as a Testability Gap.)
    use qioqio_desktop::i18n::{t, Locale, UiText};
    let samples = [
        (UiText::ModeWorkspace, UiText::ModeSettings),
        (UiText::TabProviders, UiText::TabUsageCost),
        (UiText::SettingsGeneralTitle, UiText::TabEnvironment),
        (UiText::ComposerPlaceholder, UiText::SidebarPinHint),
    ];
    let mut leaked = Vec::new();
    for (a, b) in samples {
        for key in [a, b] {
            for locale in [Locale::EnUs, Locale::ZhCn] {
                let text = t(locale, key);
                let key_like = (text.contains('.')
                    && text
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
                    && !text.contains(' '))
                    || (text.contains('_')
                        && text.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                        && text.len() > 6);
                if key_like {
                    leaked.push(format!("{text} ({locale:?})"));
                }
            }
        }
    }
    assert!(
        leaked.is_empty(),
        "catalog returned key-like strings instead of human copy: {leaked:?}"
    );
    qa_harness::record(
        "qa_testability_surface_label_scan",
        "NOTE",
        "full rendered-surface label scan needs a public element-enumeration API; this case \
         covers the i18n catalog instead",
        0,
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_i18n_settings_language_toggle_roundtrip(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_i18n_settings_language_toggle_roundtrip");
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui.navigate_rail(cx, qioqio_desktop::state::PrimaryMode::Settings);
    let before = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    ui.click(cx, "set-lang-btn");
    ui.click(cx, "set-lang-zh");
    let after = ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale);
    assert_ne!(before, after, "Settings language selector must toggle locale");
    assert!(
        ui.store_read(cx, |s| s.toasts.is_empty()),
        "language toggle must stay silent (no toast spam)"
    );
    ui.click(cx, "set-lang-btn");
    ui.click(cx, "set-lang-en");
    assert_eq!(
        ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale),
        before,
        "selecting English must restore the original locale"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_i18n_preset_titles_bilingual(_cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_i18n_preset_titles_bilingual");
    // Every preset exposes distinct EN and ZH titles (no untranslated fallbacks).
    for preset in PresetId::ALL {
        let (en, zh) = (
            preset.title_for(qioqio_desktop::i18n::Locale::EnUs),
            preset.title_for(qioqio_desktop::i18n::Locale::ZhCn),
        );
        assert!(!en.is_empty() && !zh.is_empty(), "preset {preset:?} titles must exist");
        assert_ne!(
            en, zh,
            "preset {preset:?} must be translated (EN '{en}' == ZH '{zh}')"
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_i18n_cjk_long_text_composer_and_timeline(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_i18n_cjk_long_text_composer_and_timeline");
    let ui = UiDriver::launch_empty_thread(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::ZhCn));
    let zh_long = "这是一段用于测试中文排版的长文本，包含全角标点、英文术语 Compaction、数字 12345 与表情 🎉。".repeat(6);
    ui.set_composer_text(cx, &zh_long);
    assert_eq!(ui.composer_text(cx), zh_long, "long CJK draft must round-trip");
    let (uid, _tid) = ui.seed_completed_turn(cx, "总结这个仓库", "## 摘要\n一切正常 ✅");
    assert!(
        ui.exists(cx, ElementId::Name(format!("usr-copy-btn-{uid}").into())),
        "CJK seeded turn must render interactive actions"
    );
    qa.pass();
}
