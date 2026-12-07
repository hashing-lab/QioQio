use super::*;

mod appearance;
mod environment_and_models;
mod font_picker;
mod typography_panel;
mod workspace_and_storage;

use appearance::render_settings_appearance_tab;
use environment_and_models::{
    render_settings_environment_tab, render_settings_gateway_tab, render_settings_models_tab,
};
use typography_panel::render_ui_typography_section;
use workspace_and_storage::{
    render_settings_git_worktrees_tab, render_settings_storage_toml_tab,
};

/// Primary `Settings` surface (pinned at bottom of Left Rail).
/// General & Appearance auto-save immediately; side-effectful Network & Diagnostics stay explicit.
pub fn render_settings_view(
    app_state: &Entity<AppState>,
    inputs: WorkspaceViewInputs<'_>,
    palette: &T3Palette,
    system_is_dark: bool,
    cx: &App,
) -> impl IntoElement {
    let remote_url_in = inputs.remote_ws_url;
    let remote_tok_in = inputs.remote_ws_token;
    let store = &app_state.read(cx).store;
    let active_tab = match store.settings_tab {
        SettingsTab::Appearance => SettingsTab::General,
        other => other,
    };
    let locale = store.active_locale();
    let st_nav = app_state.clone();
    let subnav_items: Vec<(SettingsTab, &'static str)> = SettingsTab::ALL
        .into_iter()
        .map(|tab| (tab, tab.label_for(locale)))
        .collect();

    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px_10()
        .py_8()
        .overflow_y_scrollbar()
        .id("settings-main-scroll")
        .child(
            v_flex()
                .w_full()
                .max_w(px(940.0))
                .mx_auto()
                .pb_16()
                .gap_6()
                .child(render_page_subtabs(
                    t(locale, UiText::ModeSettings),
                    &subnav_items,
                    active_tab,
                    palette,
                    move |tab, cx| {
                        st_nav.update(cx, |s, cx| {
                            s.store.settings_tab = tab;
                            if tab == SettingsTab::Environment {
                                s.refresh_env_self_check(cx);
                            }
                            if matches!(
                                tab,
                                SettingsTab::Gateway | SettingsTab::Models | SettingsTab::StorageToml
                            ) && s.store.http_client.gateway_config().is_some()
                            {
                                s.refresh_gateway_control(cx);
                            }
                            cx.notify();
                        });
                    },
                ))
                .child(match active_tab {
                    SettingsTab::General | SettingsTab::Appearance => {
                        render_settings_appearance_tab(
                            app_state,
                            inputs.font_stepper_focus,
                            inputs.code_font_stepper_focus,
                            inputs.ui_font_search,
                            inputs.resolved_ui_typography,
                            palette,
                            system_is_dark,
                            cx,
                        )
                    }
                    SettingsTab::Environment => {
                        render_settings_environment_tab(app_state, palette, cx)
                    }
                    SettingsTab::Gateway => {
                        render_settings_gateway_tab(app_state, palette, cx)
                    }
                    SettingsTab::Models => render_settings_models_tab(
                        app_state,
                        remote_url_in,
                        remote_tok_in,
                        palette,
                        cx,
                    ),
                    SettingsTab::GitWorktrees => {
                        render_settings_git_worktrees_tab(app_state, palette, cx)
                    }
                    SettingsTab::StorageToml => {
                        render_settings_storage_toml_tab(app_state, palette, cx)
                    }
                }),
        )
}
