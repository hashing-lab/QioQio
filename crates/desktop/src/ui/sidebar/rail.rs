use super::*;
use crate::domain::SidebarOrganizeMode;
use crate::ui::brand_icons::{BrandIcon, render_brand_icon};
use crate::ui::controls::control_button;
use gpui_kit::component::button::{Button, ButtonRounded};
use gpui_kit::{Hsla, PathBuilder, RenderOnce, canvas, point};
use std::time::Instant;

const BUTTON: f32 = 40.0;
const TAB: f32 = 48.0;
const STEP: f32 = 56.0;
const TAB_PADDING: f32 = 20.0;

#[derive(Clone, Copy, PartialEq)]
enum Destination {
    Home,
    Projects,
    Assets,
    Schedules,
}

impl Destination {
    fn active(mode: PrimaryMode, grouping: SidebarOrganizeMode) -> Self {
        match mode {
            PrimaryMode::Assets => Self::Assets,
            PrimaryMode::Schedules => Self::Schedules,
            _ if grouping == SidebarOrganizeMode::ByProject => Self::Projects,
            _ => Self::Home,
        }
    }

    fn details(self, locale: Locale) -> (&'static str, LucideIcon, &'static str) {
        match self {
            Self::Home => (
                "rail-mode-Workspace",
                LucideIcon::House,
                tr(locale, "Home", "主页"),
            ),
            Self::Projects => (
                "sb-projects",
                LucideIcon::Folders,
                tr(locale, "Projects", "项目"),
            ),
            Self::Assets => (
                "sb-assets",
                LucideIcon::Layers,
                tr(locale, "Assets", "资产"),
            ),
            Self::Schedules => (
                "sb-schedules",
                LucideIcon::Clock,
                tr(locale, "Schedules", "定时任务"),
            ),
        }
    }

    fn activate(self, state: &mut AppState, scroll: f32, cx: &mut gpui_kit::Context<AppState>) {
        match self {
            Self::Home | Self::Projects => {
                let mode = if self == Self::Home {
                    SidebarOrganizeMode::ChronologicalList
                } else {
                    SidebarOrganizeMode::ByProject
                };
                let store = &mut state.store;
                while store.primary_mode != PrimaryMode::Workspace {
                    match store.primary_mode {
                        PrimaryMode::Schedules => store.leave_schedules_page(),
                        PrimaryMode::Assets => store.close_assets_explorer(),
                        _ => {
                            if store.navigate_page_back().is_none() {
                                store.primary_mode = PrimaryMode::Workspace;
                            }
                        }
                    }
                }
                store.set_sidebar_organize_mode(mode);
            }
            Self::Assets if state.store.primary_mode != PrimaryMode::Assets => {
                state.store.open_assets_explorer(scroll);
            }
            Self::Schedules if state.store.primary_mode != PrimaryMode::Schedules => {
                state.store.open_schedules_page();
                state.refresh_schedules_from_daemon(cx);
            }
            _ => {}
        }
        cx.notify();
    }
}

pub(super) fn rail_button(
    id: &'static str,
    icon: LucideIcon,
    label: &'static str,
    active: bool,
    pal: &DesktopPalette,
) -> Button {
    control_button(id, ControlTone::Ghost, ControlSize::Default, pal)
        .p_0()
        .size(px(BUTTON))
        .rounded(ButtonRounded::Size(px(12.0)))
        .tab_stop(true)
        .accessibility_label(label)
        .tooltip(label)
        .child(Icon::new(icon).size(px(21.0)).text_color(if active {
            pal.accent
        } else {
            pal.text_secondary
        }))
}

fn with_hint(
    button: Button,
    id: &'static str,
    key: &str,
    held: bool,
    pal: &DesktopPalette,
) -> impl IntoElement {
    div()
        .relative()
        .size(px(BUTTON))
        .flex_shrink_0()
        .child(button)
        .when(held, |slot| {
            let label = crate::ui::shortcut_hints::ShortcutHints::primary_label(key);
            slot.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(pal.controls.radius_lg)
                    .bg(pal.bg_surface_elevated)
                    .child(
                        inline_label(label, pal.fonts.micro, pal)
                            .id(id)
                            .w_full()
                            .text_center()
                            .text_color(pal.text_primary)
                            .test_support(),
                    ),
            )
        })
}

pub(crate) fn render_rail(
    app_state: &Entity<AppState>,
    open_settings: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    timeline_scroll_y: f32,
    sidebar_alpha: f32,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let in_settings = settings_navigation(store.primary_mode);
    // Match the curved tab to the adjacent panel. On dark themes the rail
    // normally uses the canvas color, so reverse the two when no panel follows.
    let beside_canvas = store.primary_mode == PrimaryMode::Schedules
        || (store.primary_mode == PrimaryMode::Assets && !store.assets.left_rail_open);
    let rail_bg = if beside_canvas && palette.is_dark {
        palette.bg_sidebar
    } else {
        palette.navigation_rail()
    };
    let active = (!in_settings)
        .then(|| Destination::active(store.primary_mode, store.config.sidebar_organize_mode));
    let held = crate::ui::shortcut_hints::ShortcutHints::for_window(window).primary();
    let st_new = app_state.clone();
    let new = rail_button(
        "sb-new-thread",
        LucideIcon::Plus,
        t(locale, UiText::SidebarNewThread),
        false,
        palette,
    )
    .rounded(ButtonRounded::Size(px(BUTTON)))
    .border_1()
    .border_color(palette.border)
    .bg(palette.bg_surface_elevated)
    .on_click(move |_, _, cx| {
        st_new.update(cx, |s, cx| {
            let leaving_models = settings_navigation(s.store.primary_mode)
                && matches!(
                    s.store.settings_tab,
                    crate::state::SettingsTab::Models
                );
            while s.store.primary_mode != PrimaryMode::Workspace {
                match s.store.primary_mode {
                    PrimaryMode::Schedules => s.store.leave_schedules_page(),
                    PrimaryMode::Assets => s.store.close_assets_explorer(),
                    _ => {
                        if s.store.navigate_page_back().is_none() {
                            s.store.primary_mode = PrimaryMode::Workspace;
                        }
                    }
                }
            }
            if leaving_models {
                s.refresh_gateway_providers(cx);
            }
            let scope = s.store.sidebar_project_filter.clone();
            s.store.create_thread(scope, None);
            s.probe_acp_models_for_backend(s.store.active_agent_backend, false, cx);
            cx.notify();
        });
    });
    let settings = rail_button(
        "rail-mode-Settings",
        LucideIcon::Settings,
        t(locale, UiText::ModeSettings),
        in_settings,
        palette,
    )
    .aria_selected(in_settings)
    .when(in_settings, |button| button.bg(palette.bg_row_active))
    .on_click(open_settings);
    let destinations = [
        Destination::Home,
        Destination::Projects,
        Destination::Assets,
        Destination::Schedules,
    ];
    let index = destinations.iter().position(|d| Some(*d) == active);
    let radii = window_corner_radii(window, cx);
    v_flex()
        .id("sb-rail")
        .test_support()
        .w(px(RAIL_WIDTH))
        .h_full()
        .flex_shrink_0()
        .items_center()
        .opacity(sidebar_alpha)
        .bg(rail_bg)
        .when(!use_unified_top_titlebar(), |this| {
            this.rounded_tl(radii.top_left)
        })
        .rounded_bl(radii.bottom_left)
        .pb_3()
        .child(
            WindowDragHeader::new("rail-drag")
                .w_full()
                .h(px(64.0))
                .flex()
                .items_center()
                .justify_center()
                .child(render_brand_icon(BrandIcon::QioQio, px(32.0), palette)),
        )
        .child(with_hint(new, "sb-shortcut-new-thread", "N", held, palette))
        .child(
            v_flex()
                .w_full()
                .relative()
                .flex_shrink_0()
                .items_center()
                .py(px(TAB_PADDING))
                .gap(px(STEP - BUTTON))
                .when_some(index, |rail, index| {
                    rail.child(Indicator {
                        index,
                        fill: if beside_canvas {
                            palette.bg_canvas
                        } else {
                            palette.bg_sidebar
                        },
                    })
                })
                .children(destinations.into_iter().map(|dest| {
                    let (id, icon, title) = dest.details(locale);
                    let state = app_state.clone();
                    rail_button(id, icon, title, active == Some(dest), palette)
                        .aria_selected(active == Some(dest))
                        .on_click(move |_, _, cx| {
                            state.update(cx, |s, cx| dest.activate(s, timeline_scroll_y, cx));
                        })
                })),
        )
        .child(more::more_menu(app_state, palette, cx))
        .child(div().flex_1())
        .child(with_hint(
            settings,
            "sb-shortcut-settings",
            ",",
            held,
            palette,
        ))
}

// Keep one background behind the fixed hit targets. A second click during
// motion starts from the current position rather than the previous endpoint.
#[derive(gpui_kit::IntoElement)]
struct Indicator {
    index: usize,
    fill: Hsla,
}

struct Slide {
    from: f32,
    to: f32,
    start: Instant,
}

impl Slide {
    fn sample(&mut self, target: f32, now: Instant, reduced: bool) -> f32 {
        let t = (now.duration_since(self.start).as_secs_f32() / 0.18).min(1.0);
        let y = self.to + (self.from - self.to) * (1.0 - t).powi(3);
        if reduced {
            self.from = target;
            self.to = target;
            return target;
        }
        if self.to != target {
            self.from = y;
            self.to = target;
            self.start = now;
        }
        y
    }
}

impl RenderOnce for Indicator {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let target = self.index as f32 * STEP;
        let state = window.use_keyed_state("sb-rail-slide", cx, |_, _| Slide {
            from: target,
            to: target,
            start: Instant::now(),
        });
        let reduced = cx.reduce_motion();
        let y = state.update(cx, |slide, _| slide.sample(target, Instant::now(), reduced));
        if (y - target).abs() > 0.01 {
            window.request_animation_frame();
        }
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let x = bounds.left();
                let top = bounds.top() + px(y + TAB_PADDING + (BUTTON - TAB) / 2.0);
                let p = |dx, dy| point(x + px(dx), top + px(dy));
                let mut path = PathBuilder::fill();
                // Quarter-circle cubic handles. The two concave arcs meet the
                // list tangentially, so there is no border or seam at the join.
                let r = 16.0;
                let k = 0.552_284_8 * r;
                // Overlap 1px into the adjacent panel so fractional-DPI scaling
                // never exposes a hairline dark/light seam at the join.
                let w = RAIL_WIDTH + 1.0;
                let l = 6.0;
                path.move_to(p(w, -r));
                path.cubic_bezier_to(p(w - r, 0.), p(w, k - r), p(w - r + k, 0.));
                path.line_to(p(l + r, 0.));
                path.cubic_bezier_to(p(l, r), p(l + r - k, 0.), p(l, r - k));
                path.line_to(p(l, TAB - r));
                path.cubic_bezier_to(p(l + r, TAB), p(l, TAB - r + k), p(l + r - k, TAB));
                path.line_to(p(w - r, TAB));
                path.cubic_bezier_to(p(w, TAB + r), p(w - r + k, TAB), p(w, TAB + r - k));
                path.close();
                if let Ok(path) = path.build() {
                    window.paint_path(path, self.fill);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn interrupted_slide_has_no_jump_and_respects_reduced_motion() {
        let now = Instant::now();
        let mut slide = Slide {
            from: 0.,
            to: 0.,
            start: now,
        };
        assert_eq!(slide.sample(STEP, now, false), 0.);
        let midway = now + Duration::from_millis(80);
        let y = slide.sample(STEP, midway, false);
        assert!(y > 0. && y < STEP);
        assert_eq!(slide.sample(0., midway, false), y);
        assert_eq!(
            slide.sample(0., midway + Duration::from_millis(200), false),
            0.
        );
        assert_eq!(
            slide.sample(STEP, midway + Duration::from_millis(220), true),
            STEP
        );
    }
}
