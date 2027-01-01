//! Native GPUI Add / Edit Room Member modal wired to `DesktopStore::room_member_modal`.
//!
//! Includes one-click built-in team presets when upgrading a single-agent thread, strict official
//! local ACP selection for Antigravity (`acp:antigravity`), and honest Native-only read-only mode.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClickEvent, Entity, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Styled as _, Subscription, Window, div, px,
};

use crate::domain::{
    RoomParticipant, catalog_models, default_handle_for_backend, unique_room_handle,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::AppState;
use crate::state::app_state::RoomMemberModalState;
use crate::theme::DesktopPalette;
use crate::ui::composer::{
    assemble_model_picker_catalog_for_backend, clean_model_display_label,
};
use crate::ui::context_menu::{with_input_edit_context_menu, with_textarea_edit_context_menu};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, style_dialog_panel,
};
use crate::ui::motion;

use super::member_modal_fields::{
    MemberModelChoice, MemberModelSectionState, render_backend_selector_section,
    render_effort_selector_section, render_field_label, render_model_section,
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

fn submit_room_member_modal(
    app_state: &Entity<AppState>,
    handle_in: &Entity<InputState>,
    name_in: &Entity<InputState>,
    model_in: &Entity<InputState>,
    role_in: &Entity<TextareaState>,
    cx: &mut App,
) {
    let typed_handle = handle_in.read(cx).value().to_string();
    let typed_name = name_in.read(cx).value().to_string();
    let typed_model = model_in.read(cx).value().trim().to_owned();
    let typed_role = role_in.read(cx).value().trim().to_owned();
    app_state.update(cx, |s, cx| {
        let Some(cur_modal) = s.store.room_member_modal.clone() else {
            return;
        };
        let eff_handle = if typed_handle.trim().is_empty() && !cur_modal.handle.trim().is_empty() {
            cur_modal.handle.clone()
        } else {
            typed_handle
        };
        let eff_name = if typed_name.trim().is_empty() && !cur_modal.display_name.trim().is_empty()
        {
            cur_modal.display_name.clone()
        } else {
            typed_name
        };
        let participant = RoomParticipant {
            id: cur_modal.editing_member_id.clone().unwrap_or_default(),
            handle: eff_handle,
            display_name: eff_name,
            backend: cur_modal.backend,
            model_id: (!typed_model.is_empty())
                .then_some(typed_model)
                .or(cur_modal.model_id),
            reasoning_effort: cur_modal.reasoning_effort,
            role_prompt: (!typed_role.is_empty()).then_some(typed_role),
            read_only: cur_modal.backend == AgentBackend::Native && cur_modal.read_only,
            is_lead: cur_modal.is_lead,
        };
        let res = if cur_modal.editing_member_id.is_some() {
            s.store.update_room_member(&cur_modal.thread_id, participant)
        } else {
            s.store.add_room_member(&cur_modal.thread_id, participant)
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
}

fn collect_member_model_choices(
    store: &crate::state::DesktopStore,
    backend: AgentBackend,
) -> Vec<MemberModelChoice> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if backend == AgentBackend::Native {
        for row in assemble_model_picker_catalog_for_backend(store, AgentBackend::Native) {
            if row.requires_agent_switch.is_some()
                || crate::infra::env_check::is_forbidden_abuse_provider_id(&row.id)
                || row
                    .source_tag
                    .as_deref()
                    .is_some_and(crate::infra::env_check::is_forbidden_abuse_provider_id)
                || !seen.insert(row.id.clone())
            {
                continue;
            }
            out.push(MemberModelChoice {
                id: row.id,
                label: row.label,
                source_tag: row.source_tag,
                tooltip: row.tooltip_detail,
            });
        }
        if out.is_empty() && store.is_dev_mode() {
            for m in catalog_models() {
                if !crate::infra::env_check::is_forbidden_abuse_provider_id(&m.id)
                    && !crate::infra::env_check::is_forbidden_abuse_provider_id(&m.provider)
                    && seen.insert(m.id.clone())
                {
                    out.push(MemberModelChoice {
                        tooltip: format!("{} ({}) · {}", m.display_name, m.id, m.provider),
                        id: m.id,
                        label: m.display_name,
                        source_tag: Some(m.provider),
                    });
                }
            }
        }
    } else {
        for choice in store.dynamic_acp_models_for_backend(backend) {
            if (backend != AgentBackend::AcpAntigravity
                && crate::infra::env_check::is_forbidden_abuse_provider_id(&choice.value))
                || !seen.insert(choice.value.clone())
            {
                continue;
            }
            let label = clean_model_display_label(&choice.label, &choice.value);
            let mut tip_lines = vec![label.clone()];
            if choice.value != label {
                tip_lines.push(choice.value.clone());
            }
            if let Some(desc) = choice
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tip_lines.push(desc.to_owned());
            }
            out.push(MemberModelChoice {
                id: choice.value,
                label,
                source_tag: choice.group.filter(|g| !g.trim().is_empty()),
                tooltip: tip_lines.join("\n"),
            });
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
    let (
        locale,
        existing_participants,
        acp_backends,
        model_choices,
        is_probing_acp,
        acp_probe_error,
    ) = {
        let store = &app_state.read(cx).store;
        let participants = store
            .threads
            .iter()
            .find(|t| t.id == modal.thread_id)
            .map(|t| t.room_participants().to_vec())
            .unwrap_or_default();
        let probing =
            modal.backend != AgentBackend::Native && store.acp_probe_in_flight.contains(&modal.backend);
        let probe_err = (modal.backend != AgentBackend::Native)
            .then(|| store.acp_probe_errors.get(&modal.backend).cloned())
            .flatten();
        (
            store.active_locale(),
            participants,
            store.local_acp_backends.clone(),
            collect_member_model_choices(store, modal.backend),
            probing,
            probe_err,
        )
    };
    let is_editing = modal.editing_member_id.is_some();
    let show_presets = !is_editing && existing_participants.is_empty();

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
        let h_for_h = handle.clone();
        let n_for_h = display_name.clone();
        let m_for_h = model_id.clone();
        let r_for_h = role_prompt.clone();
        subs.push(cx.subscribe_in(&handle, window, move |_, inp, ev: &InputEvent, _, cx| {
            match ev {
                InputEvent::Change => {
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
                InputEvent::PressEnter { .. } => {
                    submit_room_member_modal(&st_h, &h_for_h, &n_for_h, &m_for_h, &r_for_h, cx);
                }
                _ => {}
            }
        }));
        let st_n = app_for_init.clone();
        let h_for_n = handle.clone();
        let n_for_n = display_name.clone();
        let m_for_n = model_id.clone();
        let r_for_n = role_prompt.clone();
        subs.push(cx.subscribe_in(&display_name, window, move |_, inp, ev: &InputEvent, _, cx| {
            match ev {
                InputEvent::Change => {
                    let val = inp.read(cx).value().to_string();
                    st_n.update(cx, |s, _| {
                        if let Some(m) = s.store.room_member_modal.as_mut() {
                            m.display_name = val;
                        }
                    });
                }
                InputEvent::PressEnter { .. } => {
                    submit_room_member_modal(&st_n, &h_for_n, &n_for_n, &m_for_n, &r_for_n, cx);
                }
                _ => {}
            }
        }));
        let st_m = app_for_init.clone();
        let h_for_m = handle.clone();
        let n_for_m = display_name.clone();
        let m_for_m = model_id.clone();
        let r_for_m = role_prompt.clone();
        subs.push(cx.subscribe_in(&model_id, window, move |_, inp, ev: &InputEvent, _, cx| {
            match ev {
                InputEvent::Change => {
                    let val = inp.read(cx).value().trim().to_owned();
                    st_m.update(cx, |s, cx| {
                        if let Some(m) = s.store.room_member_modal.as_mut() {
                            m.model_id = (!val.is_empty()).then_some(val);
                        }
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { .. } => {
                    submit_room_member_modal(&st_m, &h_for_m, &n_for_m, &m_for_m, &r_for_m, cx);
                }
                _ => {}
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
                    tr(locale, "Inherit thread model (optional)", "继承对话模型（可选）")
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

    let current_effort = modal.reasoning_effort;
    let handle_for_save = handle_in.clone();
    let name_for_save = name_in.clone();
    let model_for_save = model_in.clone();
    let role_for_save = role_in.clone();

    let vp = window.viewport_size();
    let card_w = (vp.width - px(32.0)).min(px(560.0)).max(px(320.0));
    let card_max_h = (vp.height - px(32.0)).min(px(760.0)).max(px(300.0));
    let existing_count = existing_participants.len();
    let member_label_for_remove = if !modal.display_name.trim().is_empty() {
        format!("@{} ({})", modal.handle.trim(), modal.display_name.trim())
    } else {
        format!("@{}", modal.handle.trim())
    };
    let pal_copy = *palette;

    let card = style_dialog_panel(
        v_flex()
            .id("room-member-modal")
            .w(card_w)
            .max_h(card_max_h)
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            }),
        palette,
    )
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
                                tr(locale, "Edit room member", "编辑协作成员")
                            } else {
                                tr(locale, "Add collaborator", "添加协作成员")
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
            .py_3p5()
            .gap_3()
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
                &acp_backends,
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
                                tr(locale, "Display name", "显示名称"),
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
            // Optional Model override + searchable / probed model catalog
            .child(render_model_section(
                app_state,
                &model_in,
                MemberModelSectionState {
                    backend: current_backend,
                    current_model_val: &current_model_val,
                    choices: model_choices,
                    is_probing_acp,
                    acp_probe_error: acp_probe_error.as_deref(),
                    compact_list: show_presets,
                    locale,
                },
                palette,
            ))
            // Per-member Reasoning Effort override
            .child(render_effort_selector_section(
                app_state,
                current_effort,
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
                        tr(locale, "Role prompt (optional)", "角色说明（可选）"),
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
            .rounded_bl(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
            .rounded_br(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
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
                            tr(locale, "Reset context", "重置上下文"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::RotateCcw))
                        .on_click(move |_, _, cx| {
                            st_reset.update(cx, |s, cx| {
                                s.store.reset_room_member(&tid_r, &mid_r);
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            "room-modal-remove-member",
                            tr(locale, "Remove", "移除"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Trash))
                        .on_click(move |_, window, cx| {
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            let st_confirm = st_remove.clone();
                            let tid_confirm = tid_d.clone();
                            let mid_confirm = mid_d.clone();
                            let member_lbl = member_label_for_remove.clone();
                            let is_last_member = existing_count <= 1;
                            window.open_alert_dialog(cx, move |dialog, _, cx| {
                                let loc = st_confirm.read(cx).store.active_locale();
                                let st_do = st_confirm.clone();
                                let tid_do = tid_confirm.clone();
                                let mid_do = mid_confirm.clone();
                                let title = match loc {
                                    Locale::EnUs => format!("Remove {member_lbl}?"),
                                    Locale::ZhCn => format!("移除成员 {member_lbl}？"),
                                };
                                let detail = if is_last_member {
                                    tr(
                                        loc,
                                        "Removing the last member will dissolve this multi-agent Room and return to a single-agent conversation.",
                                        "移除最后一位成员将解散当前多智能体协作房间，并退回单 Agent 对话。",
                                    )
                                } else {
                                    tr(
                                        loc,
                                        "This member will be removed from the Room roster and their private session context will no longer be routed.",
                                        "该成员将从协作房间花名册中移除，后续消息不再路由给该成员。",
                                    )
                                };
                                dialog
                                    .title(title)
                                    .entrance(DialogEntrance::None)
                                    .centered()
                                    .on_ok(|_, _, _| false)
                                    .child(
                                        div()
                                            .text_size(pal_copy.fonts.sm)
                                            .text_color(pal_copy.text_secondary)
                                            .child(detail),
                                    )
                                    .footer(
                                        h_flex()
                                            .w_full()
                                            .justify_end()
                                            .gap_2()
                                            .child(
                                                action_button(
                                                    "room-modal-remove-cancel",
                                                    tr(loc, "Cancel", "取消"),
                                                    ControlTone::Ghost,
                                                    ControlSize::Default,
                                                    &pal_copy,
                                                )
                                                .on_click(|_, window, cx| {
                                                    window.close_dialog(cx);
                                                }),
                                            )
                                            .child(
                                                action_button(
                                                    "room-modal-remove-confirm",
                                                    tr(loc, "Remove member", "移除成员"),
                                                    ControlTone::Danger,
                                                    ControlSize::Default,
                                                    &pal_copy,
                                                )
                                                .on_click(move |_, window, cx| {
                                                    st_do.update(cx, |s, cx| {
                                                        match s.store.remove_room_member(
                                                            &tid_do, &mid_do,
                                                        ) {
                                                            Ok(()) => {
                                                                s.store.close_room_member_modal();
                                                            }
                                                            Err(err) => {
                                                                if let Some(m) = s
                                                                    .store
                                                                    .room_member_modal
                                                                    .as_mut()
                                                                {
                                                                    m.error = Some(err);
                                                                }
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                    window.close_dialog(cx);
                                                }),
                                            ),
                                    )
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
                                tr(locale, "Save changes", "保存修改")
                            } else {
                                tr(locale, "Add member", "添加成员")
                            },
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            submit_room_member_modal(
                                &st_save,
                                &handle_for_save,
                                &name_for_save,
                                &model_for_save,
                                &role_for_save,
                                cx,
                            );
                        }),
                    ),
            ),
    )
    .test_support();

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("room-member-modal-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.close_room_member_modal();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(card, "anim-room-member-modal"))
        .test_support()
}
