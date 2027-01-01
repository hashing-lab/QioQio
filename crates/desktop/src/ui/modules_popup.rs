use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{
    HOT_PLUG_MODULES, ModulePreset, ModuleScope, count_scope_override_deltas,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::{AppState, ModulesPopupTarget};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, inline_label,
    segmented_control, style_dialog_panel,
};
use crate::ui::motion;
use crate::ui::workspace_views::render_module_row;

#[derive(gpui_kit::IntoElement)]
struct ModulesPopupModal {
    app_state: Entity<AppState>,
    target: ModulesPopupTarget,
    timeline_scroll_y: f32,
    palette: DesktopPalette,
}

/// Floating quick-config popup for Session or Project hot-pluggable modules, triggered via
/// right-click on any thread row or project header in the left sidebar.
pub fn render_modules_popup_modal(
    app_state: &Entity<AppState>,
    target: &ModulesPopupTarget,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    _cx: &App,
) -> impl IntoElement {
    ModulesPopupModal {
        app_state: app_state.clone(),
        target: target.clone(),
        timeline_scroll_y,
        palette: *palette,
    }
}

impl gpui_kit::RenderOnce for ModulesPopupModal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            app_state,
            target,
            timeline_scroll_y,
            palette: pal,
        } = self;
        let palette = &pal;
        let app_state = &app_state;
        let target = &target;
        let vp = window.viewport_size();
        let dialog_w = (f32::from(vp.width) - 48.0).clamp(320.0, 640.0);
        let dialog_max_h = (f32::from(vp.height) - 48.0).clamp(300.0, 620.0);
        let scroll_max_h = (dialog_max_h - 196.0).max(160.0);

        let store = &app_state.read(cx).store;
        let locale = store.active_locale();

        let (scope, target_pid, target_tid, scope_badge, title, subtitle, is_external_acp, is_local_proj) =
            match target {
                ModulesPopupTarget::Session(tid) => {
                    let thread = store.threads.iter().find(|t| t.id == *tid);
                    let proj = thread.and_then(|t| store.projects.iter().find(|p| p.id == t.project_id));
                    let title = thread
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| tid.clone());
                    let proj_name = proj
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| tr(locale, "Workspace", "工作区").to_owned());
                    let is_acp = thread.is_some_and(|t| t.agent_backend != AgentBackend::Native);
                    (
                        ModuleScope::Session,
                        thread.map(|t| t.project_id.clone()),
                        Some(tid.clone()),
                        tr(locale, "Thread modules", "对话模块配置"),
                        title,
                        proj_name,
                        is_acp,
                        false,
                    )
                }
                ModulesPopupTarget::Project(pid) => {
                    let proj = store.projects.iter().find(|p| p.id == *pid);
                    let title = proj
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| pid.clone());
                    let path = proj.map(|p| p.root_path.clone()).unwrap_or_default();
                    let local_dir = store.project_has_local_dir(pid);
                    (
                        ModuleScope::Project,
                        Some(pid.clone()),
                        None,
                        tr(locale, "Project modules", "项目模块配置"),
                        title,
                        path,
                        false,
                        local_dir,
                    )
                }
            };

    let baseline = store.modules_baseline_for_context(
        scope,
        target_pid.as_deref(),
        target_tid.as_deref(),
    );
    let baseline_chain_label = baseline.chain_label(locale);
    let resolved = store.resolve_modules_for_context(
        scope,
        target_pid.as_deref(),
        target_tid.as_deref(),
    );
    let active_count = resolved.iter().filter(|m| m.effective).count();
    let overridden_count = resolved.iter().filter(|m| m.is_overridden_in_scope).count();
    let only_overridden = store.modules_popup_only_overridden;

    let (g_add, g_rem) = count_scope_override_deltas(&store.config.module_overrides);
    let (p_add, p_rem) = target_pid
        .as_deref()
        .and_then(|pid| store.project_module_overrides(pid))
        .map(count_scope_override_deltas)
        .unwrap_or((0, 0));
    let (s_add, s_rem) = target_tid
        .as_deref()
        .and_then(|tid| store.thread_module_overrides(tid))
        .map(count_scope_override_deltas)
        .unwrap_or((0, 0));

    let fmt_delta = |a: usize, r: usize| -> String {
        match (a, r) {
            (0, 0) => tr(locale, "inherit", "继承").to_owned(),
            (a, 0) => format!("+{a}"),
            (0, r) => format!("-{r}"),
            (a, r) => format!("+{a}/-{r}"),
        }
    };

    let visible: Vec<_> = resolved
        .into_iter()
        .filter(|m| !only_overridden || m.is_overridden_in_scope)
        .collect();
    let visible_len = visible.len();

    let st_backdrop = app_state.clone();
    let st_close_x = app_state.clone();
    let st_done = app_state.clone();
    let st_filter = app_state.clone();
    let st_reset = app_state.clone();
    let st_settings = app_state.clone();

    let pid_reset = target_pid.clone();
    let tid_reset = target_tid.clone();

    let scope_icon = match scope {
        ModuleScope::Session => LucideIcon::MessageSquare,
        ModuleScope::Project => LucideIcon::Folder,
        ModuleScope::Global => LucideIcon::Globe,
    };

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("modules-popup-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.close_modules_popup();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            style_dialog_panel(
                v_flex()
                    .id("modules-popup-dialog")
                    .w(px(dialog_w))
                    .max_w_full()
                    .max_h(px(dialog_max_h))
                    .overflow_hidden(),
                palette,
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            // Header
            .child(
                h_flex()
                    .px_5()
                    .pt_4()
                    .pb_3()
                    .gap_3()
                    .items_start()
                    .justify_between()
                    .border_b_1()
                    .border_color(pal.border_subtle)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                Icon::new(scope_icon)
                                                    .size(pal.icon(12.0))
                                                    .text_color(pal.text_muted),
                                            )
                                            .child(
                                                inline_label(scope_badge, pal.fonts.micro, palette)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(pal.text_muted),
                                            ),
                                    )
                                        .child(
                                            div()
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .child(match locale {
                                                    Locale::ZhCn => format!(
                                                        "{active_count} / {} 已启用",
                                                        HOT_PLUG_MODULES.len()
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "{active_count} / {} active",
                                                        HOT_PLUG_MODULES.len()
                                                    ),
                                                }),
                                        )
                                        .when(is_local_proj, |row| {
                                            row.child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.success)
                                                    .child(tr(
                                                        locale,
                                                        "· .qioqio/profile.toml synced",
                                                        "· 自动同步 .qioqio/profile.toml",
                                                    )),
                                            )
                                        })
                                        .when(is_external_acp, |row| {
                                            row.child(
                                                div()
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.warning)
                                                    .child(tr(
                                                        locale,
                                                        "· External ACP (outer-loop active)",
                                                        "· 外部 ACP（外环模块生效）",
                                                    )),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(pal.fonts.lg)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(match (scope, locale) {
                                            (ModuleScope::Session, Locale::ZhCn) => format!(
                                                "{subtitle} · 继承链：{baseline_chain_label} → 全局 ({}) → 项目 ({}) → 本对话 ({})",
                                                fmt_delta(g_add, g_rem),
                                                fmt_delta(p_add, p_rem),
                                                fmt_delta(s_add, s_rem),
                                            ),
                                            (ModuleScope::Session, Locale::EnUs) => format!(
                                                "{subtitle} · {baseline_chain_label} → Global ({}) → Project ({}) → Session ({})",
                                                fmt_delta(g_add, g_rem),
                                                fmt_delta(p_add, p_rem),
                                                fmt_delta(s_add, s_rem),
                                            ),
                                            (_, Locale::ZhCn) => format!(
                                                "{subtitle} · 继承链：{baseline_chain_label} → 全局 ({}) → 本项目 ({})",
                                                fmt_delta(g_add, g_rem),
                                                fmt_delta(p_add, p_rem),
                                            ),
                                            (_, Locale::EnUs) => format!(
                                                "{subtitle} · {baseline_chain_label} → Global ({}) → Project ({})",
                                                fmt_delta(g_add, g_rem),
                                                fmt_delta(p_add, p_rem),
                                            ),
                                        }),
                                ),
                        )
                        .child(
                            icon_button(
                                "modules-popup-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_close_x.update(cx, |s, cx| {
                                    s.store.close_modules_popup();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Quick Filter & Preset Bar
                .child(
                    h_flex()
                        .px_5()
                        .py_2p5()
                        .gap_2()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .bg(pal.bg_canvas.opacity(0.45))
                        .border_b_1()
                        .border_color(pal.border_subtle)
                        .child(segmented_control(
                            "modules-popup-filter-seg",
                            vec![
                                SegmentedOption {
                                    id: ElementId::Name("modules-popup-flt-all".into()),
                                    label: match locale {
                                        Locale::ZhCn => {
                                            format!("全部 ({})", HOT_PLUG_MODULES.len()).into()
                                        }
                                        Locale::EnUs => {
                                            format!("All ({})", HOT_PLUG_MODULES.len()).into()
                                        }
                                    },
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("modules-popup-flt-ov".into()),
                                    label: match locale {
                                        Locale::ZhCn => format!("仅覆写 ({overridden_count})").into(),
                                        Locale::EnUs => {
                                            format!("Overridden ({overridden_count})").into()
                                        }
                                    },
                                    icon: None,
                                },
                            ],
                            usize::from(only_overridden),
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                st_filter.update(cx, |s, cx| {
                                    s.store.modules_popup_only_overridden = idx == 1;
                                    cx.notify();
                                });
                            },
                        ))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .children([
                                    (ModulePreset::Minimal, tr(locale, "Minimal", "精简")),
                                    (ModulePreset::SoftwareDev, tr(locale, "Dev", "研发")),
                                    (ModulePreset::Full, tr(locale, "All on", "全开")),
                                ]
                                .into_iter()
                                .map(|(preset, short_lbl)| {
                                    let st_p = app_state.clone();
                                    let p_ref = target_pid.clone();
                                    let t_ref = target_tid.clone();
                                    action_button(
                                        ElementId::Name(
                                            format!("modules-popup-preset-{}", preset.slug())
                                                .into(),
                                        ),
                                        short_lbl,
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let pid = p_ref.clone();
                                        let tid = t_ref.clone();
                                        st_p.update(cx, |s, cx| {
                                            s.store.apply_module_preset(
                                                scope,
                                                pid.as_deref(),
                                                tid.as_deref(),
                                                preset,
                                            );
                                            cx.notify();
                                        });
                                    })
                                }))
                                .child(
                                    action_button(
                                        "modules-popup-reset",
                                        tr(locale, "Reset", "重置"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::RotateCcw))
                                    .disabled(overridden_count == 0)
                                    .on_click(move |_, _, cx| {
                                        let pid = pid_reset.clone();
                                        let tid = tid_reset.clone();
                                        st_reset.update(cx, |s, cx| {
                                            s.store.clear_scope_module_overrides(
                                                scope,
                                                pid.as_deref(),
                                                tid.as_deref(),
                                            );
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                // Scrollable Module List
                .child(
                    v_flex()
                        .id("modules-popup-scroll")
                        .flex_1()
                        .min_h_0()
                        .max_h(px(scroll_max_h))
                        .pl_4()
                        .pr_5()
                        .py_1()
                        .overflow_y_scrollbar()
                        .when(visible.is_empty(), |col| {
                            col.child(
                                div()
                                    .py_8()
                                    .text_center()
                                    .text_size(pal.fonts.xs)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "No overrides in this scope yet. Switch to All to toggle any module.",
                                        "本层暂无覆写模块。切换至「全部」即可按需开启或关闭模块。",
                                    )),
                            )
                        })
                        .children(visible.into_iter().enumerate().map(|(idx, st)| {
                            let is_last = idx + 1 == visible_len;
                            render_module_row(
                                app_state,
                                "mod-pop",
                                st,
                                (0, 0),
                                scope,
                                target_pid.clone(),
                                target_tid.clone(),
                                false,
                                false,
                                is_last,
                                locale,
                                palette,
                            )
                        })),
                )
                // Footer
                .child(
                    h_flex()
                        .px_5()
                        .py_3()
                        .justify_between()
                        .items_center()
                        .border_t_1()
                        .border_color(pal.border_subtle)
                        .bg(pal.bg_surface)
                        .rounded_bl(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
                        .rounded_br(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
                        .child(
                            action_button(
                                "modules-popup-open-settings",
                                tr(locale, "Open in Settings", "在设置中管理"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::SlidersHorizontal))
                            .on_click(move |_, _, cx| {
                                st_settings.update(cx, |s, cx| {
                                    s.store.jump_from_modules_popup_to_settings(timeline_scroll_y);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "modules-popup-done",
                                tr(locale, "Done", "完成"),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_done.update(cx, |s, cx| {
                                    s.store.close_modules_popup();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .test_support(),
            "anim-modules-popup-modal",
        ))
        .test_support()
    }
}
