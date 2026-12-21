//! Reusable form field sections for the Add / Edit Room Member modal.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div,
};

use crate::domain::{
    BuiltInTeamPreset, RoomParticipant, ToastLevel, default_handle_for_backend, unique_room_handle,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{inline_label, style_surface_card};

pub(super) fn render_field_label(label: &'static str, palette: &DesktopPalette) -> impl IntoElement {
    div()
        .text_size(palette.fonts.xs)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_primary)
        .child(label)
}

pub(super) fn render_presets_section(
    app_state: &Entity<AppState>,
    thread_id: &str,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let presets = BuiltInTeamPreset::all();
    v_flex()
        .w_full()
        .gap_1p5()
        .child(render_field_label(
            tr(locale, "Quick Team Presets", "一键团队预设"),
            palette,
        ))
        .child(h_flex().w_full().gap_2().children(presets.into_iter().map(
            |preset| {
                let st = app_state.clone();
                let tid = thread_id.to_owned();
                let pid = preset.id;
                let pname = preset.name_for(locale);
                let pdesc = preset.description_for(locale);
                let roster_preview = preset
                    .members
                    .iter()
                    .map(|m| format!("@{}", m.handle))
                    .collect::<Vec<_>>()
                    .join(" · ");
                v_flex()
                    .id(ElementId::Name(format!("room-preset-{pid}").into()))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .p_2p5()
                    .gap_1()
                    .map(|s| style_surface_card(s, palette))
                    .hover(|s| s.border_color(palette.accent).bg(palette.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        st.update(cx, |s, cx| {
                            match s.store.apply_team_preset(&tid, pid) {
                                Ok(_) => {
                                    s.store.close_room_member_modal();
                                    let loc = s.store.active_locale();
                                    s.store.push_toast(
                                        ToastLevel::Success,
                                        tr(loc, "Team preset applied", "已应用团队预设"),
                                        Some(pname.to_owned()),
                                    );
                                }
                                Err(err) => {
                                    if let Some(m) = s.store.room_member_modal.as_mut() {
                                        m.error = Some(err);
                                    }
                                }
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                inline_label(pname, palette.fonts.xs, palette)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary),
                            )
                            .child(
                                Icon::new(LucideIcon::Sparkles)
                                    .size(palette.icon(12.0))
                                    .text_color(palette.accent),
                            ),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .font_family(palette.mono_font_family)
                            .text_color(palette.accent)
                            .truncate()
                            .child(roster_preview),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(pdesc),
                    )
                    .test_support()
            },
        )))
        .into_any_element()
}

/// Agent Runtime selector (Antigravity strictly official local ACP `agy acp`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_backend_selector_section(
    app_state: &Entity<AppState>,
    handle_in: &Entity<InputState>,
    name_in: &Entity<InputState>,
    model_in: &Entity<InputState>,
    current_backend: AgentBackend,
    is_editing: bool,
    existing_participants: &[RoomParticipant],
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .gap_1p5()
        .child(render_field_label(
            tr(locale, "Agent Runtime", "执行运行时"),
            palette,
        ))
        .child(h_flex().w_full().flex_wrap().gap_1p5().children(
            AgentBackend::ALL.into_iter().map(|backend| {
                let selected = backend == current_backend;
                let st = app_state.clone();
                let h_inp = handle_in.clone();
                let n_inp = name_in.clone();
                let m_inp = model_in.clone();
                let existing_for_b = existing_participants.to_vec();
                let prev_backend = current_backend;
                let tip = format!("{} · {}", backend.display_name(), backend.command_summary());
                h_flex()
                    .id(ElementId::Name(
                        format!("room-modal-backend-{backend:?}").into(),
                    ))
                    .cursor_pointer()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .items_center()
                    .rounded(palette.controls.radius_md)
                    .bg(if selected {
                        palette.bg_row_active
                    } else {
                        palette.bg_surface
                    })
                    .border_1()
                    .border_color(if selected {
                        palette.accent
                    } else {
                        palette.border_subtle
                    })
                    .hover(|s| s.border_color(palette.accent))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(move |_, window, cx| {
                        if !is_editing {
                            let cur_h = h_inp.read(cx).value().trim().to_owned();
                            let prev_def = default_handle_for_backend(prev_backend);
                            if cur_h.is_empty()
                                || cur_h == prev_def
                                || cur_h.starts_with(&format!("{prev_def}-"))
                            {
                                let next_h = unique_room_handle(
                                    default_handle_for_backend(backend),
                                    &existing_for_b,
                                );
                                h_inp.update(cx, |i, cx| i.set_value(next_h, window, cx));
                            }
                            let cur_n = n_inp.read(cx).value().trim().to_owned();
                            if cur_n.is_empty() || cur_n == prev_backend.display_name() {
                                n_inp.update(cx, |i, cx| {
                                    i.set_value(backend.display_name().to_owned(), window, cx)
                                });
                            }
                        }
                        m_inp.update(cx, |i, cx| {
                            i.set_placeholder(
                                if backend == AgentBackend::Native {
                                    tr(
                                        locale,
                                        "Inherit thread model (optional)",
                                        "继承会话模型（可选）",
                                    )
                                } else {
                                    tr(
                                        locale,
                                        "Agent default model (optional)",
                                        "外部 Agent 默认模型（可选）",
                                    )
                                },
                                window,
                                cx,
                            );
                        });
                        st.update(cx, |s, cx| {
                            if let Some(m) = s.store.room_member_modal.as_mut() {
                                m.backend = backend;
                                if backend != AgentBackend::Native {
                                    m.read_only = false;
                                }
                                m.error = None;
                            }
                            cx.notify();
                        });
                    })
                    .child(render_agent_runtime_icon(
                        backend,
                        palette.icon(13.5),
                        palette,
                    ))
                    .child(
                        inline_label(backend.display_name(), palette.fonts.xs, palette)
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(palette.text_primary),
                    )
                    .test_support()
            }),
        ))
        .into_any_element()
}

pub(super) fn render_model_section(
    app_state: &Entity<AppState>,
    model_in: &Entity<InputState>,
    current_model_val: &str,
    quick_models: Vec<(String, String)>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let cur_val = current_model_val.to_owned();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .child(render_field_label(
            tr(locale, "Model (Optional)", "指定模型（可选）"),
            palette,
        ))
        .child(
            div()
                .id("room-modal-model-wrap")
                .w_full()
                .min_w_0()
                .test_support()
                .child(with_input_edit_context_menu(
                    Input::new(model_in).small(),
                    model_in,
                    app_state,
                )),
        )
        .when(!quick_models.is_empty(), |col| {
            let m_clear = model_in.clone();
            let st_clear = app_state.clone();
            let is_default = cur_val.is_empty();
            col.child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        div()
                            .id("room-modal-model-inherit")
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded(palette.controls.radius_sm)
                            .bg(if is_default {
                                palette.accent_soft
                            } else {
                                palette.bg_surface
                            })
                            .border_1()
                            .border_color(if is_default {
                                palette.accent
                            } else {
                                palette.border_subtle
                            })
                            .text_size(palette.fonts.micro)
                            .text_color(if is_default {
                                palette.accent
                            } else {
                                palette.text_secondary
                            })
                            .on_click(move |_, window, cx| {
                                m_clear.update(cx, |i, cx| i.set_value("", window, cx));
                                st_clear.update(cx, |s, cx| {
                                    if let Some(m) = s.store.room_member_modal.as_mut() {
                                        m.model_id = None;
                                    }
                                    cx.notify();
                                });
                            })
                            .child(tr(locale, "Default", "默认"))
                            .test_support(),
                    )
                    .children(quick_models.into_iter().map(|(mid, label)| {
                        let active = cur_val == mid;
                        let m_pick = model_in.clone();
                        let st_pick = app_state.clone();
                        let mid_click = mid.clone();
                        div()
                            .id(ElementId::Name(
                                format!("room-modal-model-pick-{mid}").into(),
                            ))
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded(palette.controls.radius_sm)
                            .bg(if active {
                                palette.accent_soft
                            } else {
                                palette.bg_surface
                            })
                            .border_1()
                            .border_color(if active {
                                palette.accent
                            } else {
                                palette.border_subtle
                            })
                            .text_size(palette.fonts.micro)
                            .text_color(if active {
                                palette.accent
                            } else {
                                palette.text_secondary
                            })
                            .on_click(move |_, window, cx| {
                                let picked = mid_click.clone();
                                m_pick.update(cx, |i, cx| {
                                    i.set_value(picked.clone(), window, cx)
                                });
                                st_pick.update(cx, |s, cx| {
                                    if let Some(m) = s.store.room_member_modal.as_mut() {
                                        m.model_id = Some(picked);
                                    }
                                    cx.notify();
                                });
                            })
                            .child(label)
                            .test_support()
                    })),
            )
        })
        .into_any_element()
}

pub(super) fn render_role_toggles_section(
    app_state: &Entity<AppState>,
    is_lead: bool,
    is_native: bool,
    read_only: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_lead = app_state.clone();
    let st_ro = app_state.clone();
    v_flex()
        .w_full()
        .gap_2()
        .child(
            Checkbox::new("room-modal-lead-checkbox")
                .checked(is_lead)
                .label(tr(
                    locale,
                    "Room Lead (default recipient when no @handle is mentioned)",
                    "设为房间 Lead（未 @ 指定成员时的默认路由目标）",
                ))
                .on_click(move |checked, _, cx| {
                    let next = *checked;
                    st_lead.update(cx, |s, cx| {
                        if let Some(m) = s.store.room_member_modal.as_mut() {
                            m.is_lead = next;
                        }
                        cx.notify();
                    });
                }),
        )
        .when(is_native, |col| {
            col.child(
                Checkbox::new("room-modal-readonly-checkbox")
                    .checked(read_only)
                    .label(tr(
                        locale,
                        "Read-only mode (forbid file writes & mutating shell commands)",
                        "只读模式（原生成员禁止写文件与修改性命令）",
                    ))
                    .on_click(move |checked, _, cx| {
                        let next = *checked;
                        st_ro.update(cx, |s, cx| {
                            if let Some(m) = s.store.room_member_modal.as_mut() {
                                m.read_only = next;
                            }
                            cx.notify();
                        });
                    }),
            )
        })
        .when(!is_native, |col| {
            col.child(
                h_flex()
                    .id("room-modal-acp-readonly-note")
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded(palette.controls.radius_md)
                    .bg(palette.bg_sidebar)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        Icon::new(LucideIcon::Info)
                            .size(palette.icon(13.5))
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "External ACP agents manage their own tool permissions; read-only mode applies only to Native QioQio members.",
                                "外部 ACP 智能体自行管理工具权限，只读限制仅适用于原生 QioQio 成员。",
                            )),
                    )
                    .test_support(),
            )
        })
        .into_any_element()
}
