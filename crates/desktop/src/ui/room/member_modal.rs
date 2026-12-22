//! Native GPUI Add / Edit Room Member modal wired to `DesktopStore::room_member_modal`.
//!
//! Includes one-click built-in team presets when upgrading a single-agent thread, strict official
//! local ACP selection for Antigravity (`acp:antigravity`), and honest Native-only read-only mode.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClickEvent, Entity, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Styled as _, Subscription, Window, div, px,
};

use crate::domain::{
    RoomParticipant, ToastLevel, catalog_models, default_handle_for_backend, unique_room_handle,
};
use crate::i18n::tr;
use crate::infra::service::AgentBackend;
use crate::state::AppState;
use crate::state::app_state::RoomMemberModalState;
use crate::theme::DesktopPalette;
use crate::ui::composer::clean_model_display_label;
use crate::ui::context_menu::{with_input_edit_context_menu, with_textarea_edit_context_menu};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, style_floating_bubble,
};
use crate::ui::motion;

use super::member_modal_fields::{
    render_backend_selector_section, render_field_label, render_model_section,
    render_presets_section, render_role_toggles_section,
};

struct MemberModalInputs {
    handle: Entity<InputState>,
    display_name: Entity<InputState>,
    model_id: Entity<InputState>,
    role_prompt: Entity<TextareaState>,
    synced_key: Option<(u64, String, Option<String>)>,
    _subs: Vec<Subscription>,
}

fn collect_quick_models(
    store: &crate::state::DesktopStore,
    backend: AgentBackend,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if backend == AgentBackend::Native {
        for m in store.live_model_catalog.iter().filter(|m| m.enabled).take(5) {
            out.push((m.id.clone(), clean_model_display_label(&m.label, &m.id)));
        }
        if out.is_empty() {
            for m in catalog_models().into_iter().take(5) {
                out.push((m.id, m.short_badge));
            }
        }
    } else {
        for choice in store.dynamic_acp_models_for_backend(backend).into_iter().take(5) {
            let label = clean_model_display_label(&choice.label, &choice.value);
            out.push((choice.value, label));
        }
    }
    out
}

/// Renders the Add / Edit Room Member modal overlay.
pub fn render_room_member_modal(
    app_state: &Entity<AppState>,
    modal: &RoomMemberModalState,
    session_gen: u64,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let (locale, existing_participants, quick_models) = {
        let store = &app_state.read(cx).store;
        let participants = store
            .threads
            .iter()
            .find(|t| t.id == modal.thread_id)
            .map(|t| t.room_participants().to_vec())
            .unwrap_or_default();
        (
            store.active_locale(),
            participants,
            collect_quick_models(store, modal.backend),
        )
    };
    let is_editing = modal.editing_member_id.is_some();
    let show_presets = !is_editing && existing_participants.len() <= 1;

    let app_for_init = app_state.clone();
    let inputs_entity = window.use_keyed_state("room-member-modal-inputs", cx, move |window, cx| {
        let handle = cx.new(|cx| InputState::new(window, cx).placeholder("coder"));
        let display_name = cx.new(|cx| InputState::new(window, cx).placeholder("Coder"));
        let model_id = cx.new(|cx| InputState::new(window, cx).placeholder("default"));
        let role_prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder("Optional instructions for this member...")
        });
        let mut subs = Vec::new();
        let st_h = app_for_init.clone();
        subs.push(cx.subscribe_in(&handle, window, move |_, inp, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let val = inp.read(cx).value().to_string();
                st_h.update(cx, |s, cx| {
                    if let Some(m) = s.store.room_member_modal.as_mut() {
                        m.handle = val;
                        if m.error.take().is_some() {
                            cx.notify();
                        }
                    }
                });
            }
        }));
        let st_n = app_for_init.clone();
        subs.push(cx.subscribe_in(&display_name, window, move |_, inp, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let val = inp.read(cx).value().to_string();
                st_n.update(cx, |s, _| {
                    if let Some(m) = s.store.room_member_modal.as_mut() {
                        m.display_name = val;
                    }
                });
            }
        }));
        let st_m = app_for_init.clone();
        subs.push(cx.subscribe_in(&model_id, window, move |_, inp, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let val = inp.read(cx).value().trim().to_owned();
                st_m.update(cx, |s, _| {
                    if let Some(m) = s.store.room_member_modal.as_mut() {
                        m.model_id = (!val.is_empty()).then_some(val);
                    }
                });
            }
        }));
        let st_r = app_for_init.clone();
        subs.push(cx.subscribe_in(&role_prompt, window, move |_, inp, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let val = inp.read(cx).value().to_string();
                st_r.update(cx, |s, _| {
                    if let Some(m) = s.store.room_member_modal.as_mut() {
                        m.role_prompt = val;
                    }
                });
            }
        }));
        MemberModalInputs {
            handle,
            display_name,
            model_id,
            role_prompt,
            synced_key: None,
            _subs: subs,
        }
    });

    let desired_key = (
        session_gen,
        modal.thread_id.clone(),
        modal.editing_member_id.clone(),
    );
    let needs_sync = inputs_entity.read(cx).synced_key.as_ref() != Some(&desired_key);
    let (handle_in, name_in, model_in, role_in) = {
        let r = inputs_entity.read(cx);
        (
            r.handle.clone(),
            r.display_name.clone(),
            r.model_id.clone(),
            r.role_prompt.clone(),
        )
    };
    if needs_sync {
        let initial_handle = if modal.handle.is_empty() && !is_editing {
            unique_room_handle(default_handle_for_backend(modal.backend), &existing_participants)
        } else {
            modal.handle.clone()
        };
        let initial_name = if modal.display_name.is_empty() && !is_editing {
            modal.backend.display_name().to_owned()
        } else {
            modal.display_name.clone()
        };
        let initial_model = modal.model_id.clone().unwrap_or_default();
        let initial_role = modal.role_prompt.clone();
        handle_in.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "e.g. coder, reviewer", "例如 coder、reviewer"), window, cx);
            i.set_value(initial_handle, window, cx);
            i.focus(window, cx);
        });
        name_in.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Display name", "显示名称"), window, cx);
            i.set_value(initial_name, window, cx);
        });
        model_in.update(cx, |i, cx| {
            i.set_placeholder(
                if modal.backend == AgentBackend::Native {
                    tr(locale, "Inherit thread model (optional)", "继承会话模型（可选）")
                } else {
                    tr(locale, "Agent default model (optional)", "外部 Agent 默认模型（可选）")
                },
                window,
                cx,
            );
            i.set_value(initial_model, window, cx);
        });
        role_in.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Optional role prompt (e.g. Review changes read-only for regressions)",
                    "可选角色提示词（例如：以只读方式评审改动与回归风险）",
                ),
                window,
                cx,
            );
            i.set_value(initial_role, window, cx);
        });
        inputs_entity.update(cx, |state, _| {
            state.synced_key = Some(desired_key);
        });
    }

    let current_backend = modal.backend;
    let current_model_val = model_in.read(cx).value().trim().to_owned();
    let is_native = current_backend == AgentBackend::Native;
    let is_lead = modal.is_lead;
    let read_only = is_native && modal.read_only;

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_save = app_state.clone();
    let st_reset = app_state.clone();
    let st_remove = app_state.clone();

    let tid_save = modal.thread_id.clone();
    let edit_id_save = modal.editing_member_id.clone();
    let reasoning_save = modal.reasoning_effort;
    let handle_for_save = handle_in.clone();
    let name_for_save = name_in.clone();
    let model_for_save = model_in.clone();
    let role_for_save = role_in.clone();

    let card = style_floating_bubble(
        v_flex()
            .id("room-member-modal")
            .w(px(560.0))
            .max_w(px(600.0))
            .max_h(px(760.0))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            }),
        palette,
    )
    .rounded(palette.controls.radius_lg * 2.0)
    // Header
    .child(
        h_flex()
            .w_full()
            .flex_shrink_0()
            .px_5()
            .py_3p5()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::Users)
                            .size(palette.icon(16.0))
                            .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.lg)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(if is_editing {
                                tr(locale, "Edit Room Member", "编辑协作成员")
                            } else {
                                tr(locale, "Add Collaborator", "添加协作成员")
                            }),
                    ),
            )
            .child(
                icon_button(
                    "room-modal-close",
                    LucideIcon::X,
                    ControlSize::Compact,
                    palette,
                )
                .on_click(move |_: &ClickEvent, _, cx| {
                    st_close.update(cx, |s, cx| {
                        s.store.close_room_member_modal();
                        cx.notify();
                    });
                }),
            ),
    )
    // Scrollable body
    .child(
        v_flex()
            .id("room-member-modal-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .px_5()
            .py_4()
            .gap_3p5()
            // Quick Team Presets (when upgrading a single-agent thread)
            .when(show_presets, |body| {
                body.child(render_presets_section(
                    app_state,
                    &modal.thread_id,
                    locale,
                    palette,
                ))
            })
            // Agent Runtime selector (Antigravity strictly official local ACP `agy acp`)
            .child(render_backend_selector_section(
                app_state,
                &handle_in,
                &name_in,
                &model_in,
                current_backend,
                is_editing,
                &existing_participants,
                locale,
                palette,
            ))
            // @handle + Display Name
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(render_field_label(
                                tr(locale, "Handle (@mention)", "成员标识（@handle）"),
                                palette,
                            ))
                            .child(
                                h_flex()
                                    .id("room-modal-handle-wrap")
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.sm)
                                            .font_family(palette.mono_font_family)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_muted)
                                            .child("@"),
                                    )
                                    .child(div().flex_1().min_w_0().child(
                                        with_input_edit_context_menu(
                                            Input::new(&handle_in).small(),
                                            &handle_in,
                                            app_state,
                                        ),
                                    ))
                                    .test_support(),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(render_field_label(
                                tr(locale, "Display Name", "显示名称"),
                                palette,
                            ))
                            .child(
                                div()
                                    .id("room-modal-name-wrap")
                                    .w_full()
                                    .min_w_0()
                                    .test_support()
                                    .child(with_input_edit_context_menu(
                                        Input::new(&name_in).small(),
                                        &name_in,
                                        app_state,
                                    )),
                            ),
                    ),
            )
            // Optional Model override + quick catalog picks
            .child(render_model_section(
                app_state,
                &model_in,
                &current_model_val,
                quick_models,
                locale,
                palette,
            ))
            // Optional Role Prompt
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(render_field_label(
                        tr(locale, "Role Prompt (Optional)", "角色说明（可选）"),
                        palette,
                    ))
                    .child(
                        div()
                            .id("room-modal-role-wrap")
                            .w_full()
                            .min_w_0()
                            .p_2()
                            .rounded(palette.controls.radius_md)
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .test_support()
                            .child(with_textarea_edit_context_menu(
                                Textarea::new(&role_in).appearance(false).bordered(false),
                                &role_in,
                                app_state,
                            )),
                    ),
            )
            // Role checkboxes: Lead + honest Native-only Read-only
            .child(render_role_toggles_section(
                app_state, is_lead, is_native, read_only, locale, palette,
            ))
            // Validation error banner
            .when_some(modal.error.clone(), |col, err| {
                col.child(
                    h_flex()
                        .id("room-modal-error")
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .rounded(palette.controls.radius_md)
                        .bg(palette.danger_soft)
                        .border_1()
                        .border_color(palette.danger.opacity(0.35))
                        .child(
                            Icon::new(LucideIcon::CircleAlert)
                                .size(palette.icon(14.0))
                                .text_color(palette.danger),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.danger)
                                .child(err),
                        )
                        .test_support(),
                )
            }),
    )
    // Footer actions
    .child(
        h_flex()
            .w_full()
            .flex_shrink_0()
            .px_5()
            .py_3()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(palette.bg_surface_elevated)
            .border_t_1()
            .border_color(palette.border_subtle)
            .child(h_flex().items_center().gap_1p5().when_some(
                modal.editing_member_id.clone(),
                |left, edit_mid| {
                    let tid_r = modal.thread_id.clone();
                    let mid_r = edit_mid.clone();
                    let tid_d = modal.thread_id.clone();
                    let mid_d = edit_mid;
                    left.child(
                        action_button(
                            "room-modal-reset-member",
                            tr(locale, "Reset Context", "重置上下文"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::RotateCcw))
                        .on_click(move |_, _, cx| {
                            st_reset.update(cx, |s, cx| {
                                s.store.reset_room_member(&tid_r, &mid_r);
                                let loc = s.store.active_locale();
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    tr(loc, "Member context reset", "成员上下文已重置"),
                                    None,
                                );
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            "room-modal-remove-member",
                            tr(locale, "Remove", "移除"),
                            ControlTone::Danger,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Trash))
                        .on_click(move |_, _, cx| {
                            st_remove.update(cx, |s, cx| {
                                if s.store.remove_room_member(&tid_d, &mid_d).is_ok() {
                                    s.store.close_room_member_modal();
                                }
                                cx.notify();
                            });
                        }),
                    )
                },
            ))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        action_button(
                            "room-modal-cancel",
                            tr(locale, "Cancel", "取消"),
                            ControlTone::Ghost,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.store.close_room_member_modal();
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            "room-modal-save",
                            if is_editing {
                                tr(locale, "Save Changes", "保存修改")
                            } else {
                                tr(locale, "Add Member", "添加成员")
                            },
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let typed_handle = handle_for_save.read(cx).value().to_string();
                            let typed_name = name_for_save.read(cx).value().to_string();
                            let typed_model = model_for_save.read(cx).value().trim().to_owned();
                            let typed_role = role_for_save.read(cx).value().trim().to_owned();
                            st_save.update(cx, |s, cx| {
                                let Some(cur_modal) = s.store.room_member_modal.clone() else {
                                    return;
                                };
                                let eff_handle = if typed_handle.trim().is_empty()
                                    && !cur_modal.handle.trim().is_empty()
                                {
                                    cur_modal.handle.clone()
                                } else {
                                    typed_handle
                                };
                                let eff_name = if typed_name.trim().is_empty()
                                    && !cur_modal.display_name.trim().is_empty()
                                {
                                    cur_modal.display_name.clone()
                                } else {
                                    typed_name
                                };
                                let participant = RoomParticipant {
                                    id: edit_id_save.clone().unwrap_or_default(),
                                    handle: eff_handle,
                                    display_name: eff_name,
                                    backend: cur_modal.backend,
                                    model_id: (!typed_model.is_empty())
                                        .then_some(typed_model)
                                        .or(cur_modal.model_id),
                                    reasoning_effort: reasoning_save,
                                    role_prompt: (!typed_role.is_empty()).then_some(typed_role),
                                    read_only: cur_modal.backend == AgentBackend::Native
                                        && cur_modal.read_only,
                                    is_lead: cur_modal.is_lead,
                                };
                                let res = if edit_id_save.is_some() {
                                    s.store.update_room_member(&tid_save, participant)
                                } else {
                                    s.store.add_room_member(&tid_save, participant)
                                };
                                match res {
                                    Ok(_) => {
                                        s.store.close_room_member_modal();
                                    }
                                    Err(err) => {
                                        if let Some(m) = s.store.room_member_modal.as_mut() {
                                            m.error = Some(err);
                                        }
                                    }
                                }
                                cx.notify();
                            });
                        }),
                    ),
            ),
    )
    .test_support();

    div()
        .id("room-member-modal-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.modal_scrim())
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.close_room_member_modal();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(card, "anim-room-member-modal"))
        .test_support()
}
