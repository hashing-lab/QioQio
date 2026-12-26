use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px,
};

use crate::domain::{
    CANONICAL_DESKTOP_SCENARIOS, scenario_description, scenario_display_label,
};
use crate::i18n::{Locale, tr};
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
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Scenario Capabilities & Permissions",
                                    "场景权限与能力配置",
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .line_height(gpui_kit::relative(1.45))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "Customize Shell, workspace write, external read, and network permissions per scenario. Changes save automatically and take effect on new turns and scenario switches.",
                                    "可为每个场景独立开启或关闭 Shell 终端、工作区写入、工作区外直接读取与网络权限；修改后立即自动保存，并在新轮次与场景切换时生效。",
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
                .children(scenarios.into_iter().enumerate().map(|(idx, scenario_id)| {
                    let eff = cfg.effective_scenario_capabilities(scenario_id);
                    let customized = cfg.has_scenario_capability_override(scenario_id);
                    let label = scenario_display_label(scenario_id, locale);
                    let desc = scenario_description(scenario_id, locale);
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

                    v_flex()
                        .id(ElementId::Name(format!("set-scen-row-{scenario_id}").into()))
                        .w_full()
                        .min_w_0()
                        .px_4()
                        .py_3()
                        .gap_2()
                        .when(idx > 0, |row| {
                            row.border_t_1().border_color(palette.border_subtle)
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .flex_wrap()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.sm)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_primary)
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .px_1p5()
                                                        .py(px(1.0))
                                                        .rounded_sm()
                                                        .bg(palette.bg_surface_elevated)
                                                        .font_family(palette.mono_font_family)
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child(scenario_id),
                                                )
                                                .when(customized, |hdr| {
                                                    hdr.child(
                                                        div()
                                                            .px_1p5()
                                                            .py(px(1.0))
                                                            .rounded_sm()
                                                            .bg(palette.accent_soft)
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(palette.accent)
                                                            .child(tr(locale, "Custom", "已自定义")),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(desc),
                                        ),
                                )
                                .when(customized, |row| {
                                    row.child(
                                        action_button(
                                            ElementId::Name(
                                                format!("set-scen-reset-{scenario_id}").into(),
                                            ),
                                            tr(locale, "Reset", "恢复默认"),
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
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .gap_x_5()
                                .gap_y_2()
                                .pt_0p5()
                                .child(
                                    Switch::new(ElementId::Name(
                                        format!("set-scen-shell-{scenario_id}").into(),
                                    ))
                                    .checked(eff.allow_shell)
                                    .label(tr(locale, "Shell", "Shell 终端"))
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
                                )
                                .child(
                                    Switch::new(ElementId::Name(
                                        format!("set-scen-write-{scenario_id}").into(),
                                    ))
                                    .checked(eff.allow_workspace_write)
                                    .label(tr(locale, "Workspace Write", "工作区写入"))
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
                                )
                                .child(
                                    Switch::new(ElementId::Name(
                                        format!("set-scen-ext-read-{scenario_id}").into(),
                                    ))
                                    .checked(eff.allow_external_reads)
                                    .label(tr(locale, "Direct External Reads", "工作区外直接读取"))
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
                                )
                                .child(
                                    Switch::new(ElementId::Name(
                                        format!("set-scen-net-{scenario_id}").into(),
                                    ))
                                    .checked(eff.allow_network)
                                    .label(tr(locale, "Network", "允许联网"))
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
                                ),
                        )
                        .test_support()
                })),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .line_height(gpui_kit::relative(1.45))
                .text_color(palette.text_muted)
                .child(match locale {
                    Locale::ZhCn => "安全红线：即使全面放开场景能力，M10 仍会保护 .env / 私钥 / docker.sock 及高危破坏性命令；未开启「工作区外直接读取」时，常规模式会弹窗审批（支持本会话永久允许），完全访问模式直接放行。",
                    Locale::EnUs => "Hard redlines: M10 still protects .env / private keys / docker.sock and destructive commands. When Direct External Reads is off, Act mode prompts with session grants while Full Access passes through directly.",
                }),
        )
        .test_support()
        .into_any_element()
}
