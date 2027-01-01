use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::input::{Input, InputState};
use crate::ui::context_menu::{
    ContextMenuBuilder, ContextMenuTone, open_context_menu, with_input_edit_context_menu,
};
use crate::ui::popover::FloatingPopover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Selectable as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, ElementId, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
    rgb,
};

use crate::domain::{ContextChipKind, ThemeFamily, ThemePreference, ToastLevel, UiDensity};
use crate::i18n::{LanguagePreference, Locale, UiText, t, tr};
use crate::infra::config::{
    CODE_FONT_SIZE_DEFAULT, CODE_FONT_SIZE_MAX, CODE_FONT_SIZE_MIN, UI_FONT_SIZE_DEFAULT,
    UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN, WindowCloseBehavior,
};
use crate::infra::env_check::{EnvCheckCategory, EnvCheckSeverity};
use crate::infra::http_client::GatewayProviderSummary;
use crate::infra::service::AgentBackend;
use crate::state::{
    AppState, DeleteConfirmTarget, IntegrationsTab, PrimaryMode, ProviderModalTab, ResourcesTab,
    SettingsTab,
};
use crate::theme::{
    CodeThemePreference, ResolvedUiTypography, DesktopPalette, apply_desktop_theme_resolved,
    available_mono_fonts, resolve_mono_font_family,
};
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, code_theme_mini_swatch,
    icon_button, numeric_stepper_with_reset, segmented_control, select_menu_row, select_trigger,
};
use crate::ui::provider_modal::{ANTI_ABUSE_TOOLTIP, BLOCKED_ABUSE_CHANNELS, PROVIDER_TEMPLATES};

const SETTINGS_CODE_PREVIEW_SNIPPET: &str = r#"/// Independent TextMate syntax preview
pub fn route_turn(agent: &str, effort: Option<&str>) -> bool {
    let is_supported = matches!(agent, "native" | "claude-code" | "codex");
    if let Some(level) = effort {
        println!("routing {agent} with effort={level}");
    }
    is_supported
}"#;

const SETTINGS_JSON_PREVIEW_SNIPPET: &str = r#"{
  "model": "claude-sonnet-4-20250514",
  "stream": true,
  "max_tokens": 8192,
  "error": null,
  "prompt": "Inspect trace\n\"escapes\" highlighted",
  "usage": { "input_tokens": 1842, "cache_hit": true }
}"#;

const SETTINGS_TOML_PREVIEW_SNIPPET: &str = r#"# Project module override (.qioqio/profile.toml)
[plugins]
enabled = ["m01_exact_search", "m10_safety_guard"]
strict_mode = true
max_output_bytes = 65536"#;

/// Interactive GPUI `InputState` handles owned by `DesktopShell` and passed into M4.2 views.
pub struct WorkspaceViewInputs<'a> {
    pub provider_name: &'a Entity<InputState>,
    pub provider_url: &'a Entity<InputState>,
    pub add_provider_key: &'a Entity<InputState>,
    pub provider_test_model: &'a Entity<InputState>,
    pub provider_limits: &'a crate::ui::provider_modal::LimitInputs,
    pub provider_key: &'a Entity<InputState>,
    pub provider_search: &'a Entity<InputState>,
    pub oauth_code: &'a Entity<InputState>,
    pub dry_run_model: &'a Entity<InputState>,
    pub remote_ws_url: &'a Entity<InputState>,
    pub remote_ws_token: &'a Entity<InputState>,
    pub remote_relay_url: Option<&'a Entity<InputState>>,
    pub font_stepper_focus: Option<&'a FocusHandle>,
    pub code_font_stepper_focus: Option<&'a FocusHandle>,
    pub ui_font_search: Option<&'a Entity<InputState>>,
    pub modules_search: Option<&'a Entity<InputState>>,
    pub skills_search: Option<&'a Entity<InputState>>,
    pub mcp_search: Option<&'a Entity<InputState>>,
    pub research_deepseek_url: Option<&'a Entity<InputState>>,
    pub research_searxng_url: Option<&'a Entity<InputState>>,
    pub research_custom_url: Option<&'a Entity<InputState>>,
    pub research_blocked_domains: Option<&'a Entity<InputState>>,
    pub web_custom_browser_path: Option<&'a Entity<InputState>>,
    pub web_clear_flag: Option<&'a std::rc::Rc<std::cell::Cell<bool>>>,
    pub resolved_ui_typography: Option<&'a ResolvedUiTypography>,
}

fn friendly_protocol(proto: &str, locale: Locale) -> &'static str {
    match proto.trim().to_ascii_lowercase().as_str() {
        "anthropic" => "Anthropic API",
        "openai-compat" | "openai_compat" | "openai" => {
            tr(locale, "OpenAI-compatible", "OpenAI 兼容")
        }
        "google" | "gemini" => "Gemini API",
        _ => tr(locale, "Custom API", "自定义 API"),
    }
}

fn display_host(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_owned()
}

fn provider_monogram_badge(prov: &GatewayProviderSummary, palette: &DesktopPalette) -> impl IntoElement {
    let hint = format!("{} {} {}", prov.id, prov.display_name(), prov.base_url);
    let brand = BrandIcon::for_provider_or_model(&hint);

    div()
        .w(px(36.0))
        .h(px(36.0))
        .flex_shrink_0()
        .rounded_xl()
        .bg(palette.bg_sidebar)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .items_center()
        .justify_center()
        .child(render_brand_icon(brand, palette.icon(17.5), palette))
}

/// Horizontal underline sub-tabs rendered inside centered Models / Extensions pages inside Settings.
fn render_page_subtabs<T: Copy + PartialEq + 'static>(
    title: &'static str,
    items: &[(T, &'static str)],
    active: T,
    palette: &DesktopPalette,
    on_select: impl Fn(T, &mut App) + Clone + 'static,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .gap_x_1p5()
        .gap_y_1p5()
        .border_b_1()
        .border_color(palette.border_subtle)
        .children(items.iter().map(|&(item, label)| {
            let selected = item == active;
            let cb = on_select.clone();
            action_button(
                ElementId::Name(format!("subnav-{title}-{label}").into()),
                label,
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .flex_shrink_0()
            .selected(selected)
            .toggled(selected)
            .on_click(move |_, _, cx| cb(item, cx))
        }))
}

/// Flat hairline-separated list container (zero rounded box / card-in-card borders).
fn settings_group_card(palette: &DesktopPalette) -> gpui_kit::Div {
    crate::ui::controls::style_flat_section(v_flex().w_full().min_w_0(), palette)
}

fn flat_section_heading(title: &str, subtitle: Option<&str>, palette: &DesktopPalette) -> impl IntoElement {
    v_flex()
        .gap_1()
        .pb_1()
        .child(
            div()
                .text_size(palette.fs(22.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_owned()),
        )
        .when_some(subtitle, |this, sub| {
            this.child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(sub.to_owned()),
            )
        })
}

mod details;
mod integrations;
mod integrations_agents;
mod integrations_research;
mod provider_inspector;
mod resources;
mod resources_providers;
mod assets;
mod fact_cloud;
mod settings;

use integrations_agents::render_integrations_agents_tab;
use integrations_research::render_web_research_settings_section;
use provider_inspector::render_provider_inspector;
use resources_providers::render_providers_tab;

pub use assets::{
    render_asset_editor_modal, render_assets_explorer_view, render_large_asset_import_modal,
    render_structured_import_modal, trigger_assets_clipboard_paste,
};
pub use integrations::{render_integrations_view, render_integrations_view_with_inputs};
pub use resources::render_resources_view;
pub use fact_cloud::{render_fact_cloud_dock_view, render_fact_cloud_explorer_view};
pub use settings::{
    render_mcp_add_modal, render_remote_access_modal, render_remote_access_view,
    render_settings_view, render_skill_add_modal,
};
pub(crate) use settings::merged_local_skills_count;
pub(crate) use settings::modules_row::render_module_row;

fn detail_kv(label: &str, value: &str, palette: &DesktopPalette) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .child(
            div()
                .text_size(palette.fs(11.5))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fs(12.5))
                .text_color(palette.text_primary)
                .child(value.to_owned()),
        )
}

/// Option descriptor for [`segmented_control_with_disabled`], allowing individual segments to be disabled.
pub(crate) struct DisabledSegmentedOption {
    pub id: ElementId,
    pub label: gpui_kit::SharedString,
    pub disabled: bool,
    pub tooltip: Option<gpui_kit::SharedString>,
}

/// Recessed single-track SegmentedControl supporting per-segment `.disabled(...)` state and tooltips.
pub(crate) fn segmented_control_with_disabled(
    track_id: impl Into<ElementId>,
    options: Vec<DisabledSegmentedOption>,
    selected_index: usize,
    size: ControlSize,
    palette: &DesktopPalette,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    use gpui_kit::component::button::ButtonRounded;
    let pal = *palette;
    let m = pal.controls;
    let h = match size {
        ControlSize::Compact => m.compact_h,
        ControlSize::Default => m.default_h,
        ControlSize::Large => m.large_h,
    };
    let on_select = std::rc::Rc::new(on_select);
    let inset = px(2.0);
    let item_radius = (m.radius_md - inset).max(px(0.0));
    let active_bg = pal.segmented_active_bg();
    let active_border = pal.segmented_active_border();

    h_flex()
        .id(track_id)
        .h(h)
        .p(inset)
        .gap(px(2.0))
        .items_center()
        .flex_shrink_0()
        .rounded(m.radius_md)
        .bg(pal.bg_row_hover)
        .border_1()
        .border_color(pal.border_subtle)
        .children(options.into_iter().enumerate().map(|(idx, opt)| {
            let active = idx == selected_index;
            let cb = on_select.clone();
            let disabled = opt.disabled;
            action_button(opt.id, opt.label, ControlTone::Ghost, size, &pal)
                .h_full()
                .rounded(ButtonRounded::Size(item_radius))
                .selected(active)
                .toggled(active)
                .disabled(disabled)
                .when(active, |b| {
                    b.bg(active_bg)
                        .border_1()
                        .border_color(active_border)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                })
                .when(!active, |b| b.text_color(pal.text_secondary))
                .when_some(opt.tooltip, gpui_kit::component::button::Button::tooltip)
                .on_click(move |_, window, cx| {
                    if !disabled {
                        cb(idx, window, cx);
                    }
                })
        }))
        .test_support()
        .into_any_element()
}

/// Computes responsive horizontal padding (`px(16)` on narrow viewports `< 1050px`, `px(28)` wider)
/// and responsive right-hand inspector width for Settings Master-Detail views.
pub(crate) fn responsive_master_detail_metrics(
    window: &Window,
    sidebar_open: bool,
) -> (gpui_kit::Pixels, gpui_kit::Pixels, bool) {
    let vp_w = f32::from(window.viewport_size().width);
    let sidebar_w = if sidebar_open { crate::ui::sidebar::SETTINGS_WIDTH } else { 0.0 };
    let content_w = (vp_w - sidebar_w).max(400.0);
    let pad_x = if vp_w < 1050.0 { px(16.0) } else { px(28.0) };
    let inspector_w = px((content_w * 0.38).clamp(280.0, 368.0));
    let narrow_hide_empty = vp_w < 1080.0;
    (pad_x, inspector_w, narrow_hide_empty)
}

fn flat_info_row(label: &str, value: &str, palette: &DesktopPalette) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .py_3()
        .justify_between()
        .items_center()
        .gap_x_4()
        .gap_y_1()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .flex_shrink_0()
                .text_size(palette.fs(13.0))
                .text_color(palette.text_primary)
                .child(label.to_owned()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(palette.fs(12.0))
                .text_color(palette.text_muted)
                .child(value.to_owned()),
        )
}

fn setting_toggle_row(
    title: &str,
    subtitle: &str,
    id: &'static str,
    checked: bool,
    palette: &DesktopPalette,
    on_change: impl Fn(bool, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .py_3p5()
        .gap_4()
        .justify_between()
        .items_center()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_size(palette.fs(13.5))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_size(palette.fs(12.0))
                        .text_color(palette.text_muted)
                        .child(subtitle.to_owned()),
                ),
        )
        .child(
            div().flex_shrink_0().child(
                Switch::new(id)
                    .checked(checked)
                    .on_change(move |v, _, cx| on_change(*v, cx)),
            ),
        )
}

fn metric_col(label: &str, value: &str, palette: &DesktopPalette) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .p_3p5()
        .gap_1()
        .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .truncate()
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fs(18.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(value.to_owned()),
        )
}

#[allow(clippy::too_many_arguments)]
fn theme_option(
    id_slug: &str,
    title: &str,
    bg_canvas: gpui_kit::Hsla,
    bg_side: gpui_kit::Hsla,
    fg_accent: gpui_kit::Hsla,
    border_col: gpui_kit::Hsla,
    selected: bool,
    palette: &DesktopPalette,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    let preview_radius = palette.controls.radius_md;
    v_flex()
        .id(ElementId::Name(format!("set-theme-{id_slug}").into()))
        .flex_1()
        .min_w_0()
        .cursor_pointer()
        .p_3()
        .gap_2p5()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(if selected { palette.accent } else { palette.border_subtle })
        .when(!selected, |card| {
            card.hover(|s| s.bg(palette.bg_row_hover).border_color(palette.border))
        })
        .on_click(move |_, _, cx| on_click(cx))
        .child(
            // Mini UI wireframe preview (30% sidebar + 70% centered welcome composer)
            h_flex()
                .w_full()
                .h(px(80.0))
                .rounded(preview_radius)
                .overflow_hidden()
                .bg(bg_canvas)
                .border_1()
                .border_color(border_col)
                .child(
                    v_flex()
                        .w(gpui_kit::relative(0.30))
                        .h_full()
                        .p_2()
                        .gap_1p5()
                        .bg(bg_side)
                        // GPUI overflow masks are rectangular; round the painted child too.
                        .rounded_tl(preview_radius)
                        .rounded_bl(preview_radius)
                        .border_r_1()
                        .border_color(border_col.opacity(0.65))
                        .child(div().w_full().h(px(4.0)).rounded_full().bg(fg_accent.opacity(0.45)))
                        .child(div().w(gpui_kit::relative(0.82)).h(px(3.0)).rounded_full().bg(fg_accent.opacity(0.25)))
                        .child(div().w(gpui_kit::relative(0.68)).h(px(3.0)).rounded_full().bg(fg_accent.opacity(0.18))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .px_2p5()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(div().w(gpui_kit::relative(0.50)).h(px(4.5)).rounded_full().bg(fg_accent.opacity(0.55)))
                        .child(
                            h_flex()
                                .w(gpui_kit::relative(0.82))
                                .h(px(24.0))
                                .px_2()
                                .items_center()
                                .justify_end()
                                .rounded_md()
                                .bg(bg_side.opacity(0.5))
                                .border_1()
                                .border_color(fg_accent.opacity(0.35))
                                .child(
                                    div()
                                        .size(px(10.0))
                                        .rounded_full()
                                        .bg(fg_accent.opacity(0.75)),
                                ),
                        ),
                ),
        )
        .child(
            h_flex()
                .px_0p5()
                .gap_1()
                .justify_between()
                .items_center()
                .child(
                    crate::ui::controls::inline_label(title.to_owned(), palette.fonts.sm, palette)
                        .min_w_0()
                        .font_weight(if selected {
                            gpui_kit::FontWeight::SEMIBOLD
                        } else {
                            gpui_kit::FontWeight::MEDIUM
                        })
                        .text_color(palette.text_primary),
                )
                .when(selected, |r| {
                    r.child(
                        div()
                            .flex_shrink_0()
                            .size(px(18.0))
                            .rounded_full()
                            .bg(palette.accent_soft)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(LucideIcon::Check)
                                    .size(palette.icon(11.5))
                                    .text_color(palette.accent),
                            ),
                    )
                }),
        )
        .test_support()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_abuse_redlines_block_antigravity_reverse_proxy() {
        assert_eq!(ANTI_ABUSE_TOOLTIP, "QioQio 不支持滥用");
        assert!(
            PROVIDER_TEMPLATES
                .iter()
                .any(|t| t.id == "antigravity-reverse-proxy" && t.abuse_blocked),
            "Antigravity reverse-proxy template must remain disabled"
        );
        assert!(
            BLOCKED_ABUSE_CHANNELS
                .iter()
                .any(|c| c.id == "antigravity-reverse-proxy"),
            "Antigravity reverse-proxy must be listed in blocked channels"
        );
        assert!(
            !PROVIDER_TEMPLATES[0].abuse_blocked,
            "default provider template must remain a compliant API provider"
        );
    }
}
