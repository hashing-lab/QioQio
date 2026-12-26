//! Active Harness scenario row (Expanded Summary Card) and compact badge (Collapsed Pill).

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{
    AnyElement, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div,
};

use crate::domain::{
    CANONICAL_DESKTOP_SCENARIOS, DEFAULT_DESKTOP_SCENARIO_ID, normalize_desktop_scenario_id,
    scenario_description, scenario_display_label, scenario_short_badge,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};
use crate::ui::controls::inline_label;

pub(super) fn scenario_icon(scenario_id: &str) -> LucideIcon {
    match normalize_desktop_scenario_id(scenario_id).as_str() {
        "software-dev" => LucideIcon::Code,
        "code-audit" => LucideIcon::Shield,
        "zero-day-audit" => LucideIcon::ShieldAlert,
        "cyber" => LucideIcon::ShieldAlert,
        "general-collab-proposal" => LucideIcon::MessageCircle,
        "research-fast" => LucideIcon::Search,
        "deep-research" => LucideIcon::BookOpen,
        _ => LucideIcon::Blocks,
    }
}

fn build_scenario_menu(
    app_state: &Entity<AppState>,
    active_scenario_id: &str,
    locale: Locale,
) -> ContextMenuBuilder {
    let active_norm = normalize_desktop_scenario_id(active_scenario_id);
    let mut builder = ContextMenuBuilder::new("summary-scenario-menu").header(tr(
        locale,
        "Session Scenario",
        "会话场景",
    ));
    for &sc in CANONICAL_DESKTOP_SCENARIOS {
        let st = app_state.clone();
        let target = sc.to_owned();
        let checked = active_norm == sc;
        builder = builder.item_full(
            format!("sum-scenario-{sc}"),
            scenario_display_label(sc, locale),
            Some(scenario_icon(sc)),
            Some(SharedString::from(sc)),
            ContextMenuTone::Default,
            false,
            checked,
            move |_, cx| {
                let next = target.clone();
                st.update(cx, |s, cx| {
                    s.switch_local_scenario(&next, cx);
                });
            },
        );
    }
    builder
}

/// Renders the clickable Scenario identity & switcher row inside the Expanded Summary Card.
pub(super) fn render_scenario_row(
    app_state: &Entity<AppState>,
    scenario_id: &str,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let norm = normalize_desktop_scenario_id(scenario_id);
    let is_specialized = norm != DEFAULT_DESKTOP_SCENARIO_ID;
    let label = scenario_display_label(&norm, locale);
    let desc = scenario_description(&norm, locale);
    let tip = format!(
        "{label} ({norm}) — {desc} · {}",
        tr(locale, "Click to switch scenario", "点击切换场景")
    );
    let st_menu = app_state.clone();
    let current_for_menu = norm.clone();

    h_flex()
        .id("summary-scenario-row")
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .rounded_md()
        .items_center()
        .justify_between()
        .gap_2()
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            let menu = build_scenario_menu(&st_menu, &current_for_menu, locale);
            open_context_menu(&st_menu, ev.position, menu, window, cx);
            cx.stop_propagation();
        })
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .min_w_0()
                .child(
                    Icon::new(scenario_icon(&norm))
                        .size(palette.icon(13.5))
                        .text_color(if is_specialized {
                            palette.accent
                        } else {
                            palette.text_muted
                        }),
                )
                .child(
                    inline_label(tr(locale, "Scenario", "场景"), palette.fonts.xs, palette)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_secondary),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(if is_specialized {
                            palette.accent_soft
                        } else {
                            palette.bg_row_hover
                        })
                        .child(
                            inline_label(label, palette.fonts.micro, palette)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(if is_specialized {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                }),
                        ),
                )
                .child(
                    Icon::new(LucideIcon::ChevronDown)
                        .size(palette.icon(11.0))
                        .text_color(palette.text_muted),
                ),
        )
        .test_support()
        .into_any_element()
}

/// Renders a compact scenario chip inside the collapsed Summary Pill when a specialized
/// (non-`minimal`) scenario is active. Returns `None` for `minimal` to keep the pill uncluttered.
pub(super) fn render_pill_scenario_chip(
    scenario_id: &str,
    locale: Locale,
    palette: &DesktopPalette,
) -> Option<AnyElement> {
    let norm = normalize_desktop_scenario_id(scenario_id);
    if norm == DEFAULT_DESKTOP_SCENARIO_ID {
        return None;
    }
    let badge = scenario_short_badge(&norm, locale);
    Some(
        h_flex()
            .id("summary-pill-scenario")
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                Icon::new(scenario_icon(&norm))
                    .size(palette.icon(11.5))
                    .text_color(palette.accent),
            )
            .child(
                div()
                    .text_size(palette.fonts.micro)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(palette.accent)
                    .child(badge),
            )
            .test_support()
            .into_any_element(),
    )
}
