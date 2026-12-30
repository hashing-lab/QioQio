use super::super::*;
use crate::domain::{ModulePreset, ModuleScope, count_scope_override_deltas};
use crate::state::ModulesPopover;
use crate::ui::controls::{
    FLOATING_BUBBLE_PADDING, FLOATING_BUBBLE_ROW_RADIUS, style_floating_bubble,
};
use crate::ui::motion;

fn format_delta_badge(added: usize, removed: usize) -> Option<String> {
    match (added, removed) {
        (0, 0) => None,
        (a, 0) => Some(format!("+{a}")),
        (0, r) => Some(format!("-{r}")),
        (a, r) => Some(format!("+{a}/-{r}")),
    }
}

pub(super) fn build_modules_project_picker(
    app_state: &Entity<AppState>,
    selected_project_id: Option<&str>,
    is_open: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let selected_proj = selected_project_id
        .and_then(|pid| store.projects.iter().find(|p| p.id == pid));
    let trigger_label = selected_proj
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "Select project", "选择项目").to_owned());

    let app = app_state.clone();
    let st_open = app_state.clone();
    let pal = *palette;

    FloatingPopover::new("set-modules-proj-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(6.0))
        .open(is_open)
        .on_open_change(move |open, _, cx| {
            st_open.update(cx, |s, cx| {
                s.store.modules_active_popover = open.then_some(ModulesPopover::Project);
                cx.notify();
            });
        })
        .trigger(select_trigger(
            "set-modules-proj-btn",
            Some(
                Icon::new(LucideIcon::Folder)
                    .size(pal.controls.icon_sm)
                    .text_color(pal.accent)
                    .into_any_element(),
            ),
            trigger_label,
            px(210.0),
            palette,
        ))
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store = &app.read(cx).store;
            let cur_id = store.effective_modules_target_project_id();
            let projects = store.projects.clone();

            motion::animate_popover(
                style_floating_bubble(
                    v_flex()
                        .w(px(300.0))
                        .max_h(px(320.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .overflow_y_scrollbar()
                        .id("set-modules-proj-list")
                        .children(projects.into_iter().map(|proj| {
                            let selected = cur_id.as_deref() == Some(proj.id.as_str());
                            let (a, r) = count_scope_override_deltas(&proj.module_overrides);
                            let meta = format_delta_badge(a, r).map(Into::into);
                            let pid = proj.id.clone();
                            let st_pick = app.clone();
                            let pop_c = pop.clone();
                            let monogram = proj.monogram();

                            let badge = div()
                                .w(px(22.0))
                                .h(px(22.0))
                                .flex_shrink_0()
                                .rounded_md()
                                .bg(if selected {
                                    pal.accent_soft
                                } else {
                                    pal.bg_surface
                                })
                                .border_1()
                                .border_color(if selected {
                                    pal.accent.opacity(0.45)
                                } else {
                                    pal.border_subtle
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(if selected {
                                    pal.accent
                                } else {
                                    pal.text_secondary
                                })
                                .child(monogram)
                                .into_any_element();

                            select_menu_row(
                                ElementId::Name(format!("set-modules-proj-opt-{}", proj.id).into()),
                                Some(badge),
                                proj.name,
                                meta,
                                selected,
                                None,
                                &pal,
                                move |window, cx| {
                                    let id = pid.clone();
                                    st_pick.update(cx, |s, cx| {
                                        s.store.modules_selected_project_id = Some(id);
                                        s.store.modules_active_popover = None;
                                        cx.notify();
                                    });
                                    pop_c.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            )
                        })),
                    &pal,
                ),
                "anim-set-modules-proj-pop",
            )
            .into_any_element()
        })
        .into_any_element()
}

pub(super) fn build_modules_session_picker(
    app_state: &Entity<AppState>,
    selected_thread_id: Option<&str>,
    is_open: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let selected_thread = selected_thread_id
        .and_then(|tid| store.threads.iter().find(|t| t.id == tid));
    let trigger_label = selected_thread
        .map(|t| t.title.clone())
        .unwrap_or_else(|| tr(locale, "No active session", "暂无会话").to_owned());

    let app = app_state.clone();
    let st_open = app_state.clone();
    let pal = *palette;

    FloatingPopover::new("set-modules-sess-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(6.0))
        .open(is_open)
        .on_open_change(move |open, _, cx| {
            st_open.update(cx, |s, cx| {
                s.store.modules_active_popover = open.then_some(ModulesPopover::Session);
                cx.notify();
            });
        })
        .trigger(select_trigger(
            "set-modules-sess-btn",
            Some(
                Icon::new(LucideIcon::MessageSquare)
                    .size(pal.controls.icon_sm)
                    .text_color(pal.accent)
                    .into_any_element(),
            ),
            trigger_label,
            px(230.0),
            palette,
        ))
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store = &app.read(cx).store;
            let cur_id = store.effective_modules_target_thread_id();
            let projects = store.projects.clone();
            let threads: Vec<_> = store
                .threads
                .iter()
                .filter(|t| !t.archived)
                .cloned()
                .collect();

            motion::animate_popover(
                style_floating_bubble(
                    v_flex()
                        .w(px(340.0))
                        .max_h(px(340.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .overflow_y_scrollbar()
                        .id("set-modules-sess-list")
                        .when(threads.is_empty(), |col| {
                            col.child(
                                div()
                                    .px_2p5()
                                    .py_3()
                                    .text_size(pal.fonts.xs)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "No active sessions yet.",
                                        "暂无可用会话。",
                                    )),
                            )
                        })
                        .children(threads.into_iter().map(|th| {
                            let selected = cur_id.as_deref() == Some(th.id.as_str());
                            let (a, r) = count_scope_override_deltas(&th.module_overrides);
                            let proj_name = projects
                                .iter()
                                .find(|p| p.id == th.project_id)
                                .map(|p| p.name.as_str())
                                .unwrap_or("workspace");
                            let meta: Option<gpui_kit::SharedString> = match format_delta_badge(a, r)
                            {
                                Some(delta) => Some(format!("{proj_name} · {delta}").into()),
                                None => Some(proj_name.to_owned().into()),
                            };
                            let tid = th.id.clone();
                            let st_pick = app.clone();
                            let pop_c = pop.clone();

                            select_menu_row(
                                ElementId::Name(format!("set-modules-sess-opt-{}", th.id).into()),
                                Some(
                                    Icon::new(LucideIcon::MessageSquare)
                                        .size(pal.controls.icon_sm)
                                        .text_color(if selected {
                                            pal.accent
                                        } else {
                                            pal.text_muted
                                        })
                                        .into_any_element(),
                                ),
                                th.title,
                                meta,
                                selected,
                                None,
                                &pal,
                                move |window, cx| {
                                    let id = tid.clone();
                                    st_pick.update(cx, |s, cx| {
                                        s.store.modules_selected_thread_id = Some(id);
                                        s.store.modules_active_popover = None;
                                        cx.notify();
                                    });
                                    pop_c.update(cx, |p, cx| p.dismiss(window, cx));
                                },
                            )
                        })),
                    &pal,
                ),
                "anim-set-modules-sess-pop",
            )
            .into_any_element()
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_modules_preset_picker(
    app_state: &Entity<AppState>,
    scope: ModuleScope,
    target_project_id: Option<String>,
    target_thread_id: Option<String>,
    is_open: bool,
    disabled: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let app = app_state.clone();
    let st_open = app_state.clone();
    let pal = *palette;

    if disabled {
        return select_trigger(
            "set-modules-preset-btn",
            Some(
                Icon::new(LucideIcon::SlidersHorizontal)
                    .size(pal.controls.icon_sm)
                    .text_color(pal.text_muted)
                    .into_any_element(),
            ),
            tr(locale, "Apply preset", "应用预设"),
            px(144.0),
            palette,
        )
        .disabled(true)
        .into_any_element();
    }

    FloatingPopover::new("set-modules-preset-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(6.0))
        .open(is_open)
        .on_open_change(move |open, _, cx| {
            st_open.update(cx, |s, cx| {
                s.store.modules_active_popover = open.then_some(ModulesPopover::Preset);
                cx.notify();
            });
        })
        .trigger(select_trigger(
            "set-modules-preset-btn",
            Some(
                Icon::new(LucideIcon::SlidersHorizontal)
                    .size(pal.controls.icon_sm)
                    .text_color(pal.accent)
                    .into_any_element(),
            ),
            tr(locale, "Apply preset", "应用预设"),
            px(144.0),
            palette,
        ))
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let pid_base = target_project_id.clone();
            let tid_base = target_thread_id.clone();

            motion::animate_popover(
                style_floating_bubble(
                    v_flex()
                        .w(px(320.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .children(ModulePreset::ALL.into_iter().map(|preset| {
                            let st_apply = app.clone();
                            let pop_c = pop.clone();
                            let pid = pid_base.clone();
                            let tid = tid_base.clone();

                            v_flex()
                                .id(ElementId::Name(
                                    format!("set-modules-preset-{}", preset.slug()).into(),
                                ))
                                .cursor_pointer()
                                .w_full()
                                .px_2p5()
                                .py_2()
                                .gap_0p5()
                                .rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
                                .hover(move |s| s.bg(pal.action_hover()))
                                .active(move |s| s.bg(pal.bg_row_active))
                                .on_click(move |_, window, cx| {
                                    let p_ref = pid.clone();
                                    let t_ref = tid.clone();
                                    st_apply.update(cx, |s, cx| {
                                        s.store.apply_module_preset(
                                            scope,
                                            p_ref.as_deref(),
                                            t_ref.as_deref(),
                                            preset,
                                        );
                                        s.store.modules_active_popover = None;
                                        cx.notify();
                                    });
                                    pop_c.update(cx, |p, cx| p.dismiss(window, cx));
                                })
                                .child(
                                    div()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.text_primary)
                                        .child(preset.title_for(locale)),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(preset.desc_for(locale)),
                                )
                                .test_support()
                        })),
                    &pal,
                ),
                "anim-set-modules-preset-pop",
            )
            .into_any_element()
        })
        .into_any_element()
}
