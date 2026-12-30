use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{
    CANONICAL_DESKTOP_SCENARIOS, scenario_description, scenario_display_label,
};
use crate::i18n::tr;
use crate::infra::config::ScenarioCapabilityKind;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button};

const DISPLAY_SCENARIO_ORDER: &[&str] = &[
    "cyber",
    "code-audit",
    "software-dev",
    "minimal",
    "infinity",
    "general-collab-proposal",
    "research-fast",
    "deep-research",
];

fn ordered_scenarios() -> Vec<&'static str> {
    let mut out = Vec::with_capacity(CANONICAL_DESKTOP_SCENARIOS.len());
    for id in DISPLAY_SCENARIO_ORDER {
        if CANONICAL_DESKTOP_SCENARIOS.contains(id) {
            out.push(*id);
        }
    }
    for id in CANONICAL_DESKTOP_SCENARIOS {
        if !out.contains(id) {
            out.push(*id);
        }
    }
    out
}

pub(super) fn render_scenario_capabilities_section(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let has_any_override = cfg
        .scenario_capabilities
        .values()
        .any(|ov| !ov.is_empty());
    let st_reset_all = app_state.clone();
    let scenarios = ordered_scenarios();

    v_flex()
        .id("set-scenario-capabilities")
        .w_full()
        .min_w_0()
        .gap_3()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Scenario Permission Matrix",
                                    "场景权限矩阵",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .line_height(gpui_kit::relative(1.45))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Customize Shell, workspace writes, approval-free external reads, and network access per scenario. When approval-free external read is off, Act mode prompts for confirmation while Full Access passes through; built-in safety guards always protect .env, private keys, and docker.sock.",
                                    "按场景配置 Shell、工作区写入、免审批读取工作区外文件与联网权限（自动保存）。关闭「区外免批」时，普通模式会弹窗审批、完全访问模式直接放行；.env / 私钥 / docker.sock 红线始终受内置安全守卫保护。",
                                )),
                        ),
                )
                .when(has_any_override, |row| {
                    row.child(
                        action_button(
                            "set-scen-reset-all",
                            tr(locale, "Reset All", "全部恢复默认"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_reset_all.update(cx, |s, cx| {
                                s.store.config.scenario_capabilities.clear();
                                s.store.save_config();
                                cx.notify();
                            });
                        }),
                    )
                }),
        )
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .rounded_xl()
                .border_1()
                .border_color(palette.border_subtle)
                .bg(palette.bg_surface)
                .overflow_hidden()
                // Fixed 9x4 Matrix Header
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px_3p5()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .bg(palette.bg_sidebar)
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "Scenario", "场景")),
                        )
                        .child(matrix_col_header(tr(locale, "Shell", "Shell"), palette))
                        .child(matrix_col_header(tr(locale, "Write", "工作区写"), palette))
                        .child(matrix_col_header(
                            tr(locale, "Ext. Read", "区外免批"),
                            palette,
                        ))
                        .child(matrix_col_header(tr(locale, "Network", "联网"), palette))
                        .when(has_any_override, |hdr| {
                            hdr.child(div().w(px(58.0)).flex_shrink_0())
                        }),
                )
                // Compact 1-row-per-scenario entries
                .children(scenarios.into_iter().enumerate().map(|(idx, scenario_id)| {
                    let eff = cfg.effective_scenario_capabilities(scenario_id);
                    let customized = cfg.has_scenario_capability_override(scenario_id);
                    let label = scenario_display_label(scenario_id, locale);
                    let desc = scenario_description(scenario_id, locale);
                    let tip_meta = format!("{label} ({scenario_id}) — {desc}");
                    let st_shell = app_state.clone();
                    let st_write = app_state.clone();
                    let st_read = app_state.clone();
                    let st_net = app_state.clone();
                    let st_reset = app_state.clone();
                    let sid_shell = scenario_id.to_owned();
                    let sid_write = scenario_id.to_owned();
                    let sid_read = scenario_id.to_owned();
                    let sid_net = scenario_id.to_owned();
                    let sid_reset = scenario_id.to_owned();

                    h_flex()
                        .id(ElementId::Name(format!("set-scen-row-{scenario_id}").into()))
                        .w_full()
                        .min_w_0()
                        .px_3p5()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .when(idx > 0, |row| {
                            row.border_t_1().border_color(palette.border_subtle)
                        })
                        .child(
                            v_flex()
                                .id(ElementId::Name(
                                    format!("set-scen-meta-{scenario_id}").into(),
                                ))
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.0))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip_meta.clone()).build(window, cx)
                                })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(label),
                                        )
                                        .when(customized, |hdr| {
                                            hdr.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(palette.fonts.micro)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.accent)
                                                    .child(tr(locale, "· Custom", "· 已自定义")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(desc),
                                ),
                        )
                        .child(matrix_switch_cell(
                            Switch::new(ElementId::Name(
                                format!("set-scen-shell-{scenario_id}").into(),
                            ))
                            .small()
                            .checked(eff.allow_shell)
                            .on_change(move |v, _, cx| {
                                let val = *v;
                                let sid = sid_shell.clone();
                                st_shell.update(cx, |s, cx| {
                                    s.store.config.set_scenario_capability(
                                        &sid,
                                        ScenarioCapabilityKind::Shell,
                                        val,
                                    );
                                    s.store.save_config();
                                    cx.notify();
                                });
                            }),
                        ))
                        .child(matrix_switch_cell(
                            Switch::new(ElementId::Name(
                                format!("set-scen-write-{scenario_id}").into(),
                            ))
                            .small()
                            .checked(eff.allow_workspace_write)
                            .on_change(move |v, _, cx| {
                                let val = *v;
                                let sid = sid_write.clone();
                                st_write.update(cx, |s, cx| {
                                    s.store.config.set_scenario_capability(
                                        &sid,
                                        ScenarioCapabilityKind::WorkspaceWrite,
                                        val,
                                    );
                                    s.store.save_config();
                                    cx.notify();
                                });
                            }),
                        ))
                        .child(matrix_switch_cell(
                            Switch::new(ElementId::Name(
                                format!("set-scen-ext-read-{scenario_id}").into(),
                            ))
                            .small()
                            .checked(eff.allow_external_reads)
                            .on_change(move |v, _, cx| {
                                let val = *v;
                                let sid = sid_read.clone();
                                st_read.update(cx, |s, cx| {
                                    s.store.config.set_scenario_capability(
                                        &sid,
                                        ScenarioCapabilityKind::ExternalReads,
                                        val,
                                    );
                                    s.store.save_config();
                                    cx.notify();
                                });
                            }),
                        ))
                        .child(matrix_switch_cell(
                            Switch::new(ElementId::Name(
                                format!("set-scen-net-{scenario_id}").into(),
                            ))
                            .small()
                            .checked(eff.allow_network)
                            .on_change(move |v, _, cx| {
                                let val = *v;
                                let sid = sid_net.clone();
                                st_net.update(cx, |s, cx| {
                                    s.store.config.set_scenario_capability(
                                        &sid,
                                        ScenarioCapabilityKind::Network,
                                        val,
                                    );
                                    s.store.save_config();
                                    cx.notify();
                                });
                            }),
                        ))
                        .when(has_any_override, |row| {
                            row.child(
                                h_flex()
                                    .w(px(58.0))
                                    .flex_shrink_0()
                                    .justify_end()
                                    .when(customized, |slot| {
                                        slot.child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("set-scen-reset-{scenario_id}").into(),
                                                ),
                                                tr(locale, "Reset", "恢复"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let sid = sid_reset.clone();
                                                st_reset.update(cx, |s, cx| {
                                                    s.store.config.reset_scenario_capabilities(&sid);
                                                    s.store.save_config();
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                    }),
                            )
                        })
                        .test_support()
                })),
        )
        .test_support()
        .into_any_element()
}

fn matrix_col_header(label: &'static str, palette: &DesktopPalette) -> impl IntoElement {
    div()
        .w(px(74.0))
        .flex_shrink_0()
        .text_center()
        .text_size(palette.fonts.micro)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(palette.text_muted)
        .child(label)
}

fn matrix_switch_cell(switch: Switch) -> impl IntoElement {
    h_flex()
        .w(px(74.0))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .child(switch)
}
