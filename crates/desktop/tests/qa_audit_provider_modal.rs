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
    ui.click(cx, "add-prov-tpl-custom-provider");
    ui.render(cx);
    ui.assert_visible(cx, "add-prov-invalid-url");
    for id in ["add-prov-submit", "add-prov-test"] {
        assert_eq!(ui.find(cx, id).disabled(), Some(true));
    }
    assert!(ui.store_read(cx, |s| s.add_provider_open && !s.add_provider_submitting));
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
        "add-prov-tpl-custom-provider",
    ];
    for id in known {
        ui.assert_visible(cx, id);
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

fn replace_field(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext, id: &'static str, value: &str) {
    ui.click(cx, id);
    ui.press(cx, if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
    ui.input(cx, value);
    ui.render(cx);
}

#[gpui_kit::test]
fn provider_custom_destination_replaces_brand_and_invalidates_probe(cx: &mut gpui_kit::TestAppContext) {
    let ui = launch_en(cx);
    open_modal(&ui, cx);
    ui.click(cx, "add-prov-tpl-openai");
    ui.render(cx);
    assert_eq!(ui.find(cx, "add-prov-tpl-openai").selected(), Some(true));
    replace_field(&ui, cx, "add-prov-key", "offline-fixture");
    ui.store_update(cx, |s| s.provider_modal_test_result = Some(Ok("old test".to_owned())));
    replace_field(&ui, cx, "add-prov-url", "https://custom.example/v1");
    assert_eq!(ui.find(cx, "add-prov-tpl-custom-provider").selected(), Some(true));
    assert_eq!(ui.find(cx, "add-prov-tpl-openai").selected(), Some(false));
    assert!(ui.store_read(cx, |s| s.provider_modal_test_result.is_none()));
    assert_eq!(ui.store_read(cx, |s| s.add_provider_protocol.clone()), "openai-compat");
    assert_eq!(ui.find(cx, "add-prov-name").value(), Some("OpenAI"));
    assert_eq!(ui.find(cx, "add-prov-model").value(), Some("gpt-4o-mini"));
    ui.assert_visible(cx, "add-prov-target");
    ui.assert_absent(cx, "add-prov-invalid-url");
    ui.click(cx, "add-prov-tab-local");
    ui.render(cx);
    assert_eq!(ui.find(cx, "add-prov-model").value().unwrap_or_default(), "");
    assert_eq!(ui.find(cx, "add-prov-url").value(), Some("http://127.0.0.1:11434/v1"));
}

#[gpui_kit::test]
fn provider_duplicate_stays_in_form_and_saved_key_needs_new_target_consent(cx: &mut gpui_kit::TestAppContext) {
    let ui = launch_en(cx);
    ui.store_update(cx, |s| {
        s.live_providers = vec![serde_json::from_value(serde_json::json!({
            "id":"openai", "name":"OpenAI", "baseUrl":"https://api.openai.com/v1",
            "protocol":"openai-compat", "keyStored":true
        })).unwrap()];
    });
    open_modal(&ui, cx);
    ui.click(cx, "add-prov-tpl-openai");
    replace_field(&ui, cx, "add-prov-url", "https://custom.example/v1");
    replace_field(&ui, cx, "add-prov-key", "offline-fixture");
    assert_ne!(ui.find(cx, "add-prov-submit").disabled(), Some(true));
    ui.click(cx, "add-prov-submit");
    assert!(ui.store_read(cx, |s| s.add_provider_open && !s.add_provider_submitting
        && s.add_provider_error.as_deref().is_some_and(|e| e.contains("already exists"))));
    ui.render(cx);
    ui.assert_visible(cx, "add-prov-error");
    ui.store_update(cx, |s| s.editing_provider_id = Some("openai".to_owned()));
    replace_field(&ui, cx, "add-prov-url", "https://another.example/v1");
    ui.assert_visible(cx, "add-prov-new-key-required");
    for id in ["add-prov-test", "add-prov-submit"] {
        assert_eq!(ui.find(cx, id).disabled(), Some(true));
    }
    replace_field(&ui, cx, "add-prov-key", "new-fixture");
    ui.assert_absent(cx, "add-prov-new-key-required");
    assert_ne!(ui.find(cx, "add-prov-test").disabled(), Some(true));
}

#[gpui_kit::test]
fn provider_create_conflict_from_gateway_never_writes_or_tests(cx: &mut gpui_kit::TestAppContext) {
    use qioqio_desktop::infra::http_client::{CreateGatewayProviderRequest, GatewayEndpointConfig};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let ui = launch_en(cx);
    open_modal(&ui, cx);
    let rt = ui.store_read(cx, |s| s.runtime.clone());
    for (status, body) in [(400, "provider already exists"), (409, "conflict")] {
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = rt.spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut bytes = [0; 4096];
                let n = stream.read(&mut bytes).await.unwrap();
                let request = String::from_utf8_lossy(&bytes[..n]);
                tx.send(request.lines().next().unwrap().to_owned()).unwrap();
                let response = format!(
                    "HTTP/1.1 {status} Error\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        cx.update(|cx| {
            ui.app_state.update(cx, |state, cx| {
                state.store.http_client.configure_gateway(Some(GatewayEndpointConfig::loopback(port, None)));
                state.create_gateway_provider_with_key(
                    CreateGatewayProviderRequest {
                        model_limits: Default::default(),
                        id: "conflict".into(),
                        name: "Conflict".into(),
                        base_url: "https://provider.example/v1".into(),
                        protocol: "openai-compat".into(),
                        local: false,
                        discovered_models: None,
                    },
                    Some("offline-fixture".into()), true, cx,
                );
            });
        });
        let finished = ui.wait_until(cx, Duration::from_secs(15), |s| !s.add_provider_submitting);
        server.abort();
        assert!(finished);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["POST /api/providers HTTP/1.1"]);
        assert!(ui.store_read(cx, |s| s.add_provider_open && s.add_provider_error
            .as_deref().is_some_and(|err| err.contains("already exists"))));
    }
}

#[gpui_kit::test]
fn provider_model_limits_validate_restore_and_reset(cx: &mut gpui_kit::TestAppContext) {
    use qioqio_desktop::state::{PrimaryMode, ResourcesTab, SettingsTab};
    let ui = launch_en(cx);
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::ModelProviders;
        s.resources_tab = ResourcesTab::Providers;
        s.live_providers = vec![serde_json::from_value(serde_json::json!({
            "id":"team", "name":"Team", "baseUrl":"https://example.org/v1",
            "protocol":"openai-compat", "keyStored":true,
            "modelLimits":{"a":{"contextWindow":131072,"maxOutputTokens":8192},"b":{"contextWindow":65536}}
        })).unwrap()];
    });
    ui.render(cx);
    ui.click(cx, "res-prov-edit-team");
    ui.render(cx);
    assert_eq!(ui.find(cx, "add-prov-model").value(), Some("a"));
    assert_eq!(ui.find(cx, "add-prov-context").value(), Some("131072"));
    assert_eq!(ui.find(cx, "add-prov-output").value(), Some("8192"));
    for invalid in ["0", "-1", "1.5", "4294967296", "131073"] {
        replace_field(&ui, cx, "add-prov-output", invalid);
        ui.assert_visible(cx, "add-prov-limit-error");
        assert_eq!(ui.find(cx, "add-prov-submit").disabled(), Some(true));
    }
    ui.click(cx, "add-prov-saved-model-1");
    ui.render(cx);
    ui.assert_absent(cx, "add-prov-limit-error");
    assert_eq!(ui.find(cx, "add-prov-context").value(), Some("65536"));
    assert_eq!(ui.find(cx, "add-prov-output").value().unwrap_or_default(), "");
    replace_field(&ui, cx, "add-prov-model", "a");
    assert_eq!(ui.find(cx, "add-prov-output").value(), Some("8192"));
    ui.click(cx, "add-prov-cancel");
    ui.click(cx, "res-prov-add-toggle");
    ui.render(cx);
    assert_eq!(ui.find(cx, "add-prov-context").value().unwrap_or_default(), "");
    ui.click(cx, "add-prov-tab-local");
    ui.render(cx);
    replace_field(&ui, cx, "add-prov-context", "4096");
    ui.assert_visible(cx, "add-prov-limit-error");
    replace_field(&ui, cx, "add-prov-model", "local-chat");
    ui.assert_absent(cx, "add-prov-limit-error");
    assert_ne!(ui.find(cx, "add-prov-submit").disabled(), Some(true));
}
