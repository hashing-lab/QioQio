use super::*;

mod about;
mod appearance;
mod asset_space_inspector;
mod environment_and_models;
mod fact_cloud_inspector;
mod font_picker;
mod mcp;
pub use mcp::render_mcp_add_modal;
pub(crate) mod modules;
mod modules_inspector;
mod modules_pickers;
pub(crate) mod modules_row;
mod remote_hub_panel;
pub use remote_hub_panel::render_remote_access_modal;
mod remote_hub_sections;
mod scenario_capabilities;
mod skills;
pub(crate) use skills::merged_local_skills_count;
pub use skills::render_skill_add_modal;
mod speech;
mod typography_panel;
mod web_viewer;
mod workspace_and_storage;

use about::render_settings_about_tab;
use appearance::render_settings_appearance_tab;
use environment_and_models::{
    render_settings_environment_tab, render_settings_gateway_tab, render_settings_models_tab,
};
use mcp::render_settings_mcp_tab;
use modules::render_settings_modules_tab;
use skills::render_settings_skills_tab;
use typography_panel::render_ui_typography_section;
use workspace_and_storage::{
    render_settings_git_worktrees_tab, render_settings_storage_toml_tab,
};

/// Primary `Settings` surface (Preferences, Capabilities [Models / Skill / MCP / Extensions /
/// Modules], Runtime, Workspace, System). General & Appearance auto-save immediately; side-effectful
/// Network & Diagnostics stay explicit.
pub fn render_settings_view(
    app_state: &Entity<AppState>,
    inputs: WorkspaceViewInputs<'_>,
    palette: &DesktopPalette,
    system_is_dark: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let remote_url_in = inputs.remote_ws_url;
    let remote_tok_in = inputs.remote_ws_token;
    let store = &app_state.read(cx).store;
    let active_tab = match store.settings_tab {
        SettingsTab::Appearance => SettingsTab::General,
        other => other,
    };

    // Delegate full-height Master-Detail `Models` (`Resources`), `Extensions` (`Integrations`),
    // `Skills`, `MCP`, and `Modules` directly so their own scroll panes and pinned right-hand
    // inspectors stay full-height.
    match active_tab {
        SettingsTab::ModelProviders => {
            return render_resources_view(app_state, inputs, palette, window, cx).into_any_element();
        }
        SettingsTab::Extensions => {
            return render_integrations_view_with_inputs(app_state, Some(&inputs), palette, cx)
                .into_any_element();
        }
        SettingsTab::Skills => {
            return render_settings_skills_tab(
                app_state,
                inputs.skills_search,
                palette,
                window,
                cx,
            );
        }
        SettingsTab::Mcp => {
            return render_settings_mcp_tab(app_state, inputs.mcp_search, palette, window, cx);
        }
        SettingsTab::Modules => {
            return render_settings_modules_tab(app_state, inputs.modules_search, palette, window, cx);
        }
        _ => {}
    }

    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px(px(if f32::from(window.viewport_size().width) < 1050.0 { 24.0 } else { 40.0 }))
        .py_8()
        .overflow_y_scrollbar()
        .id("settings-main-scroll")
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .max_w(px(if active_tab == SettingsTab::General { 680.0 } else { 940.0 }))
                .mx_auto()
                .pb_16()
                .gap_6()
                .child(match active_tab {
                    SettingsTab::General | SettingsTab::Appearance => {
                        render_settings_appearance_tab(
                            app_state,
                            inputs.font_stepper_focus,
                            inputs.code_font_stepper_focus,
                            inputs.ui_font_search,
                            inputs.resolved_ui_typography,
                            inputs.web_custom_browser_path,
                            inputs.web_clear_flag,
                            palette,
                            system_is_dark,
                            cx,
                        )
                    }
                    SettingsTab::ModelProviders
                    | SettingsTab::Extensions
                    | SettingsTab::Skills
                    | SettingsTab::Mcp
                    | SettingsTab::Modules => unreachable!(),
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
                        inputs.remote_relay_url,
                        palette,
                        cx,
                    ),
                    SettingsTab::GitWorktrees => {
                        render_settings_git_worktrees_tab(app_state, palette, window, cx)
                    }
                    SettingsTab::StorageToml => {
                        render_settings_storage_toml_tab(app_state, palette, cx)
                    }
                    SettingsTab::About => {
                        render_settings_about_tab(app_state, palette, cx)
                    }
                }),
        )
        .into_any_element()
}

/// Standalone full-page Remote Access console opened from the main sidebar's `More → Remote Access`.
pub fn render_remote_access_view(
    app_state: &Entity<AppState>,
    remote_relay_url_in: Option<&Entity<InputState>>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let locale = app_state.read(cx).store.active_locale();
    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .px(px(if f32::from(window.viewport_size().width) < 1050.0 {
            24.0
        } else {
            40.0
        }))
        .py_8()
        .overflow_y_scrollbar()
        .id("remote-access-main-scroll")
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .max_w(px(940.0))
                .mx_auto()
                .pb_16()
                .gap_6()
                .child(flat_section_heading(
                    tr(locale, "Remote Access", "远程访问"),
                    Some(tr(
                        locale,
                        "Continue from your phone or browser anytime, privately encrypted with automatic fastest route.",
                        "用手机或浏览器随时继续你的工作，全程加密，自动选择最快线路。",
                    )),
                    palette,
                ))
                .child(remote_hub_panel::render_remote_hub_settings_section(
                    app_state,
                    remote_relay_url_in,
                    true,
                    palette,
                    cx,
                )),
        )
        .into_any_element()
}
