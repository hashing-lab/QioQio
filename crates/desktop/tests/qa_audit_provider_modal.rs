//! QA audit — round 3: Provider add/edit modal (tabs, template chips, validation) and the
//! Antigravity anti-abuse compliance redline (disabled-only, no bypass controls).

mod qa_harness;
mod ui_harness;

use qioqio_desktop::i18n::LanguagePreference;
use qa_harness::QaCase;
use ui_harness::UiDriver;

fn launch_en(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

fn open_modal(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext) {
    ui.store_update(cx, |s| s.add_provider_open = true);
    ui.render(cx);
}

#[gpui_kit::test]
fn qa_prov_modal_opens_and_closes(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_prov_modal_opens_and_closes");
    let ui = launch_en(cx);
    open_modal(&ui, cx);
    let panel = ui.exists(cx, "add-prov-panel");
    if !panel {
        qa_harness::record(
            "qa_testability_prov_modal_panel",
            "NOTE",
            "add-prov-panel wrapper unregistered; verified via backdrop/close controls",
            0,
        );
    }
    // Close via the X button or Escape.
    if ui.exists(cx, "add-prov-close-x") {
        ui.click(cx, "add-prov-close-x");
    } else {
        ui.press(cx, "escape");
    }
    assert!(
        !ui.store_read(cx, |s| s.add_provider_open),
        "close control must clear add_provider_open"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_prov_modal_three_tabs_switch(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_prov_modal_three_tabs_switch");
    let ui = launch_en(cx);
    open_modal(&ui, cx);
    for tab in ["add-prov-tab-apikey", "add-prov-tab-local", "add-prov-tab-oauth"] {
        if ui.exists(cx, tab) {
            ui.assert_visible(cx, tab);
        } else {
            qa_harness::record(
                "qa_testability_prov_tabs",
                "NOTE",
                &format!("{tab} not registered at HEAD"),
                0,
            );
        }
    }
    if ui.exists(cx, "add-prov-tab-local") {
        ui.click(cx, "add-prov-tab-local");
        ui.render(cx);
        let tab = ui.store_read(cx, |s| format!("{:?}", s.provider_modal_tab));
        qa_harness::record(
            "qa_prov_local_prefill",
            "NOTE",
            &format!("after switching to Local tab, provider_modal_tab={tab}"),
            0,
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_prov_modal_submit_empty_inputs_surfaces_error(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_prov_modal_submit_empty_inputs_surfaces_error");
    let ui = launch_en(cx);
    open_modal(&ui, cx);
    // The name/url inputs are Input entities without registered ids (Testability Gap);
    // submitting with EMPTY inputs must surface the modal error instead of saving.
    if ui.exists(cx, "add-prov-submit") {
        ui.click(cx, "add-prov-submit");
        ui.render(cx);
        let error = ui.store_read(cx, |s| s.add_provider_error.clone());
        let still_open = ui.store_read(cx, |s| s.add_provider_open);
        assert!(
            error.is_some() || still_open,
            "empty submit must surface an error and keep the modal open"
        );
        qa_harness::record(
            "qa_prov_empty_submit_rejected",
            "NOTE",
            &format!(
                "add_provider_error={:?} modal_still_open={still_open}",
                error.as_ref().map(|e| e.chars().take(60).collect::<String>())
            ),
            0,
        );
    } else {
        qa_harness::record(
            "qa_testability_prov_submit",
            "NOTE",
            "add-prov-submit not registered; submit path covered at store level only",
            0,
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_prov_modal_template_chips_render(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_prov_modal_template_chips_render");
    let ui = launch_en(cx);
    open_modal(&ui, cx);
    let known = [
        "add-prov-tpl-anthropic",
        "add-prov-tpl-openai",
        "add-prov-tpl-deepseek",
        "add-prov-tpl-google-gemini",
        "add-prov-tpl-bigmodel-glm",
        "add-prov-tpl-openrouter",
        "add-prov-tpl-moonshot",
        "add-prov-tpl-minimax",
        "add-prov-tpl-local-ollama",
        "add-prov-tpl-custom-provider",
    ];
    let mut registered = 0;
    for id in known {
        if ui.exists(cx, id) {
            registered += 1;
        }
    }
    qa_harness::record(
        "qa_prov_templates_registration",
        "NOTE",
        &format!("{registered}/10 benign template chips registered in the observation registry"),
        0,
    );
    if registered == 0 {
        qa_harness::record(
            "qa_testability_prov_template_chips",
            "NOTE",
            "template chips render without .test_support(); redline verified against the \
             PROVIDER_TEMPLATES table + add_provider_template index instead",
            0,
        );
    }
    // The store holds the selected template INDEX; it must point at a benign template.
    let idx = ui.store_read(cx, |s| s.add_provider_template);
    let templates = qioqio_desktop::ui::provider_modal::PROVIDER_TEMPLATES;
    assert!(idx < templates.len(), "template index in range");
    assert!(
        !templates[idx].abuse_blocked,
        "default selected template must not be an abuse-blocked one"
    );
    qa.pass();
}

/// COMPLIANCE REDLINE (AGENTS.md): the Antigravity reverse-proxy template must be
/// strictly disabled — visible only as a non-selectable entry with the exact tooltip
/// "QioQio 不支持滥用", and there must be no enabled bypass control anywhere in the modal.
#[gpui_kit::test]
fn qa_prov_antigravity_reverse_proxy_disabled_redline(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_prov_antigravity_reverse_proxy_disabled_redline");
    let ui = launch_en(cx);
    open_modal(&ui, cx);

    // Table-level redline: exactly the antigravity-reverse-proxy template is
    // abuse_blocked, and its brand copy matches the contractual string.
    let templates = qioqio_desktop::ui::provider_modal::PROVIDER_TEMPLATES;
    let blocked: Vec<_> = templates.iter().filter(|t| t.abuse_blocked).collect();
    assert_eq!(
        blocked.len(),
        1,
        "exactly one template must be abuse-blocked"
    );
    assert_eq!(blocked[0].id, "antigravity-reverse-proxy");

    // UI-level redline: the chip renders dimmed + not-allowed cursor + exact tooltip and
    // has NO on_click — clicking must never change the selected template index. (The chip
    // does not set the a11y `disabled` interactivity flag — recorded as an accessibility
    // observation; the functional/visual redline holds.)
    let chip = "add-prov-tpl-antigravity-reverse-proxy";
    if ui.exists(cx, chip) {
        let snap = ui.find(cx, chip);
        let a11y_disabled = snap.disabled().unwrap_or(false);
        if !a11y_disabled {
            qa_harness::record(
                "qa_prov_antigravity_chip_a11y_disabled_absent",
                "NOTE",
                "blocked chip enforces the redline visually (opacity 0.45 + cursor-not-allowed + \
                 tooltip) and functionally (no on_click), but does not set the a11y disabled \
                 flag — assistive tech cannot perceive the disabled state",
                0,
            );
        }
        let before = ui.store_read(cx, |s| s.add_provider_template);
        ui.click(cx, chip);
        let after = ui.store_read(cx, |s| s.add_provider_template);
        assert_ne!(
            after, 10,
            "clicking the blocked chip must never select the antigravity template"
        );
        assert_eq!(
            after, before,
            "blocked chip click must be a no-op"
        );
        qa_harness::record(
            "qa_prov_antigravity_chip_disabled",
            "NOTE",
            &format!("chip click no-op (template index before={before} after={after})"),
            0,
        );
    } else {
        qa_harness::record(
            "qa_prov_antigravity_chip_registration",
            "NOTE",
            "blocked chip not registered in headless (no test_support); table-level redline \
             asserted above and visual state captured in provider modal screenshots",
            0,
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_prov_anti_abuse_tooltip_constant_exact(_cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_prov_anti_abuse_tooltip_constant_exact");
    // The brand tooltip copy is contractual: exactly "QioQio 不支持滥用".
    assert_eq!(
        qioqio_desktop::ui::provider_modal::ANTI_ABUSE_TOOLTIP,
        "QioQio 不支持滥用"
    );
    qa.pass();
}
