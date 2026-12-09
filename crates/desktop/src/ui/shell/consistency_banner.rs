use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px, rgba,
};

use crate::i18n::{Locale, tr};
use crate::infra::version_consistency::{
    ComponentIdentityCheck, RuntimeConsistencyReport,
};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};
use crate::ui::motion;

/// Returns `true` when the simplified fallback version-consistency modal should be shown.
///
/// Never interrupts the user while a silent background auto-upgrade is running or queued for
/// `CLI` / `Daemon`. Opens only when silent auto-upgrade failed, no automatic local repair path
/// exists, or `Desktop` itself requires a user-confirmed restart.
#[must_use]
pub(super) fn is_runtime_consistency_modal_open(store: &crate::state::DesktopStore) -> bool {
    if store.runtime_consistency_silent_upgrading {
        return false;
    }
    let Some(report) = store.runtime_consistency.as_ref() else {
        return false;
    };
    if !report.has_mismatch() {
        return false;
    }
    let sig = report.mismatch_signature();
    if store.runtime_consistency_dismissed_sig.as_deref() == Some(sig.as_str()) {
        return false;
    }
    if !store.config.use_in_memory_db
        && report.can_silent_auto_upgrade()
        && store.runtime_consistency_auto_attempted_sig.as_deref() != Some(sig.as_str())
        && store.runtime_consistency_last_error.is_none()
    {
        return false;
    }
    true
}

/// Renders the simplified, compact fallback modal when silent background component upgrade fails
/// or when the Desktop window itself requires a restart.
pub(super) fn render_runtime_consistency_modal(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> Option<AnyElement> {
    let store = &app_state.read(cx).store;
    if !is_runtime_consistency_modal_open(store) {
        return None;
    }
    let report = store.runtime_consistency.as_ref()?;

    let locale = store.active_locale();
    let repairing = store.runtime_consistency_repairing;
    let has_action = report.has_automatic_action();
    let desktop_needs_restart = report.desktop_relaunch_path().is_some();
    let last_error = store.runtime_consistency_last_error.clone();
    let auto_failed = last_error.is_some()
        || store.runtime_consistency_auto_attempted_sig.as_deref()
            == Some(report.mismatch_signature().as_str());

    let (title, subtitle) = if auto_failed {
        (
            tr(locale, "Auto-Update Failed", "组件自动更新失败"),
            tr(
                locale,
                "Could not update automatically. Retry or check Settings.",
                "自动升级未成功，请重试或在设置中检查。",
            ),
        )
    } else if desktop_needs_restart {
        (
            tr(locale, "Restart Required", "需要重启桌面端"),
            tr(
                locale,
                "A newer Desktop build is ready. Restart to apply.",
                "已检测到新版桌面端，重启后即可生效。",
            ),
        )
    } else {
        (
            tr(locale, "Component Update Needed", "组件版本不一致"),
            tr(
                locale,
                "Some components are out of date with Desktop.",
                "部分组件版本与当前桌面端不匹配。",
            ),
        )
    };

    let primary_label = if repairing {
        tr(locale, "Updating…", "正在更新…")
    } else if auto_failed {
        tr(locale, "Retry Update", "重试更新")
    } else if desktop_needs_restart {
        tr(locale, "Restart Now", "立即重启")
    } else {
        tr(locale, "Update Now", "立即更新")
    };

    let mismatched_checks: Vec<ComponentIdentityCheck> = report
        .all_checks()
        .into_iter()
        .filter(|c| c.status.is_mismatch())
        .cloned()
        .collect();

    let (badge_icon, badge_fg, badge_bg) = if auto_failed {
        (LucideIcon::CircleX, palette.danger, palette.danger_soft)
    } else {
        (
            LucideIcon::ShieldAlert,
            palette.warning,
            palette.warning_soft,
        )
    };

    let st_backdrop = app_state.clone();
    let st_close_x = app_state.clone();
    let st_later = app_state.clone();
    let st_repair = app_state.clone();

    Some(
        div()
            .id("runtime-consistency-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x0000_0058))
            .on_click(move |_, _, cx| {
                if !repairing {
                    st_backdrop.update(cx, |s, cx| {
                        s.dismiss_runtime_consistency_banner(cx);
                    });
                }
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("runtime-consistency-modal")
                    .w(px(420.0))
                    .max_w(px(440.0))
                    .rounded_2xl()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .shadow_lg()
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .test_support()
                    // Compact Header
                    .child(
                        h_flex()
                            .px_5()
                            .pt_4()
                            .pb_3p5()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_start()
                                    .gap_3()
                                    .child(
                                        div()
                                            .size(px(30.0))
                                            .flex_shrink_0()
                                            .rounded_lg()
                                            .bg(badge_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(badge_icon)
                                                    .size(palette.icon(15.0))
                                                    .text_color(badge_fg),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.body)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(palette.text_secondary)
                                                    .child(subtitle),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("consistency-dismiss-btn")
                                    .flex_shrink_0()
                                    .size(px(26.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .when(!repairing, |el| {
                                        el.cursor_pointer()
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .on_click(move |_, _, cx| {
                                                st_close_x.update(cx, |s, cx| {
                                                    s.dismiss_runtime_consistency_banner(cx);
                                                });
                                            })
                                    })
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tr(locale, "Dismiss (Esc)", "稍后再说 (Esc)"))
                                            .build(window, cx)
                                    })
                                    .child(
                                        Icon::new(LucideIcon::X)
                                            .size(palette.icon(14.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    )
                    // Minimal Body: only mismatched components (zero paths, zero SHA hashes, zero overlap)
                    .child(
                        v_flex()
                            .px_5()
                            .pb_4()
                            .gap_2p5()
                            .child(
                                v_flex()
                                    .id("consistency-detail-rows")
                                    .w_full()
                                    .rounded_xl()
                                    .bg(palette.bg_canvas)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .px_3p5()
                                    .py_2()
                                    .gap_1p5()
                                    .test_support()
                                    .children(mismatched_checks.into_iter().map(|chk| {
                                        let bin_name = chk.component.binary_name();
                                        h_flex()
                                            .id(ElementId::Name(
                                                format!("consistency-row-{bin_name}").into(),
                                            ))
                                            .w_full()
                                            .min_w_0()
                                            .py(px(2.0))
                                            .items_center()
                                            .justify_between()
                                            .gap_3()
                                            .test_support()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(palette.fonts.xs)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(chk.component.display_name()),
                                            )
                                            .child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("consistency-badge-{bin_name}")
                                                            .into(),
                                                    ))
                                                    .flex_shrink_0()
                                                    .px_2()
                                                    .py(px(2.0))
                                                    .rounded_md()
                                                    .bg(palette.warning_soft)
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.warning)
                                                    .child(chk.status.label(locale))
                                                    .test_support(),
                                            )
                                    })),
                            )
                            .when_some(last_error, |body, err_text| {
                                let err_tip = err_text.clone();
                                body.child(
                                    div()
                                        .id("consistency-error-box")
                                        .w_full()
                                        .px_3()
                                        .py_2()
                                        .rounded_lg()
                                        .bg(palette.danger_soft)
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.danger)
                                        .truncate()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(err_tip.clone()).build(window, cx)
                                        })
                                        .child(err_text)
                                        .test_support(),
                                )
                            }),
                    )
                    // Minimal Footer
                    .child(
                        h_flex()
                            .px_5()
                            .py_3()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_canvas)
                            .child(
                                action_button(
                                    "consistency-later-btn",
                                    tr(locale, "Later", "稍后再说"),
                                    ControlTone::Secondary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .disabled(repairing)
                                .on_click(move |_, _, cx| {
                                    st_later.update(cx, |s, cx| {
                                        s.dismiss_runtime_consistency_banner(cx);
                                    });
                                }),
                            )
                            .when(has_action, |row| {
                                row.child(
                                    h_flex()
                                        .id("consistency-relaunch-btn")
                                        .h(palette.controls.default_h)
                                        .px_3p5()
                                        .rounded(palette.controls.radius_md)
                                        .items_center()
                                        .gap_1p5()
                                        .bg(palette.accent)
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.on_accent)
                                        .when(repairing, |el| el.opacity(0.65))
                                        .when(!repairing, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .on_click(move |_, _, cx| {
                                                    st_repair.update(cx, |s, cx| {
                                                        s.repair_and_relaunch_runtime_consistency(
                                                            cx,
                                                        );
                                                    });
                                                })
                                        })
                                        .child(
                                            Icon::new(LucideIcon::RefreshCw)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.on_accent),
                                        )
                                        .child(primary_label)
                                        .test_support(),
                                )
                            }),
                    ),
                "anim-runtime-consistency-modal",
            ))
            .into_any_element(),
    )
}

/// Renders the 3-component (`Desktop`, `CLI`, `Daemon`) build-fingerprint table inside
/// `Settings → Environment` using natural flex sizing so badges and fingerprints never overlap.
pub(crate) fn render_consistency_component_rows(
    checks: Vec<ComponentIdentityCheck>,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    v_flex()
        .id("consistency-detail-rows")
        .w_full()
        .rounded_xl()
        .bg(palette.bg_canvas)
        .border_1()
        .border_color(palette.border_subtle)
        .px_3p5()
        .py_2p5()
        .gap_2p5()
        .test_support()
        .children(checks.into_iter().map(|chk| {
            let mismatch = chk.status.is_mismatch();
            let status_fg = if mismatch {
                palette.warning
            } else {
                palette.success
            };
            let status_bg = if mismatch {
                palette.warning_soft
            } else {
                palette.success_soft
            };
            let fp_text = match chk.short_actual_fp() {
                Some(actual) if actual != chk.short_expected_fp() => {
                    format!("{actual} → {}", chk.short_expected_fp())
                }
                Some(actual) => actual.to_owned(),
                None => format!("— → {}", chk.short_expected_fp()),
            };
            let profile_text = match chk.actual_profile.as_deref() {
                Some(p) if p != chk.expected_profile => {
                    format!("{p} ≠ {}", chk.expected_profile)
                }
                Some(p) => p.to_owned(),
                None => chk.expected_profile.clone(),
            };
            let path_display = chk
                .binary_path
                .as_ref()
                .map(|p| crate::infra::git::shorten_display_path(p))
                .unwrap_or_else(|| chk.detail.clone());
            let path_tip = chk
                .binary_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| chk.detail.clone());
            let bin_name = chk.component.binary_name();

            v_flex()
                .id(ElementId::Name(format!("consistency-row-{bin_name}").into()))
                .w_full()
                .min_w_0()
                .gap_0p5()
                .test_support()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(chk.component.display_name()),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("consistency-badge-{bin_name}").into(),
                                        ))
                                        .flex_shrink_0()
                                        .px_2()
                                        .py(px(1.0))
                                        .rounded_sm()
                                        .bg(status_bg)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(status_fg)
                                        .child(chk.status.label(locale))
                                        .test_support(),
                                ),
                        )
                        .child(
                            div()
                                .id(ElementId::Name(format!("consistency-fp-{bin_name}").into()))
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .justify_end()
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .text_color(if mismatch {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(format!("{fp_text} · {profile_text}")),
                                )
                                .test_support(),
                        ),
                )
                .child(
                    div()
                        .id(ElementId::Name(
                            format!("consistency-path-{bin_name}").into(),
                        ))
                        .w_full()
                        .min_w_0()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .truncate()
                        .tooltip(move |window, cx| {
                            Tooltip::new(path_tip.clone()).build(window, cx)
                        })
                        .child(path_display),
                )
        }))
        .into_any_element()
}

/// Renders the persistent Build Consistency section card inside `Settings → Environment`.
pub(crate) fn render_consistency_settings_card(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let report: Option<RuntimeConsistencyReport> = store.runtime_consistency.clone();
    let checking = store.runtime_consistency_checking;
    let repairing = store.runtime_consistency_repairing;

    let st_check = app_state.clone();
    let st_repair = app_state.clone();
    let has_mismatch = report
        .as_ref()
        .is_some_and(RuntimeConsistencyReport::has_mismatch);
    let has_action = report
        .as_ref()
        .is_some_and(RuntimeConsistencyReport::has_automatic_action);

    let summary_text = match report.as_ref() {
        None => tr(
            locale,
            "Desktop, CLI, and Daemon build consistency has not been checked yet.",
            "尚未检测三端构建一致性。",
        )
        .to_owned(),
        Some(rep) if rep.has_mismatch() => rep.headline(locale),
        Some(rep) => match locale {
            Locale::ZhCn => format!("三端构建一致（检测于 {}）", rep.checked_at),
            Locale::EnUs => format!("All components match (checked {})", rep.checked_at),
        },
    };

    let dot_color = match report.as_ref() {
        None => palette.text_muted,
        Some(rep) if rep.has_mismatch() => palette.warning,
        Some(_) => palette.success,
    };

    let action_label = if repairing {
        tr(locale, "Updating…", "正在更新…")
    } else if let Some(ref rep) = report {
        rep.primary_action_label(locale)
    } else {
        tr(locale, "Update", "立即更新")
    };

    v_flex()
        .id("env-consistency-card")
        .p_3p5()
        .gap_2p5()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(if has_mismatch {
            palette.warning
        } else {
            palette.border
        })
        .test_support()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(div().size(px(8.0)).rounded_full().bg(dot_color))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Component Build Consistency",
                                            "三端构建一致性",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(summary_text),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when(has_mismatch && has_action, |row| {
                            row.child(
                                action_button(
                                    "env-consistency-relaunch",
                                    action_label,
                                    ControlTone::Primary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_repair.update(cx, |s, cx| {
                                        s.repair_and_relaunch_runtime_consistency(cx);
                                    });
                                }),
                            )
                        })
                        .child(
                            action_button(
                                "env-consistency-recheck",
                                if checking {
                                    tr(locale, "Checking…", "检查中…")
                                } else {
                                    tr(locale, "Check", "检查")
                                },
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_check.update(cx, |s, cx| {
                                    s.check_runtime_consistency(cx);
                                });
                            }),
                        ),
                ),
        )
        .when_some(report, |col, rep| {
            let checks: Vec<ComponentIdentityCheck> =
                rep.all_checks().into_iter().cloned().collect();
            col.child(render_consistency_component_rows(checks, palette, locale))
        })
        .into_any_element()
}
