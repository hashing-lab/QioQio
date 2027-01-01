//! Reusable form field sections for the Add / Edit Room Member modal.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{
    BuiltInTeamPreset, ReasoningEffort, RoomParticipant, default_handle_for_backend,
    unique_room_handle,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::{AcpBackendStatus, AgentBackend};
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
            tr(locale, "Quick team presets", "快速团队预设"),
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
                                    let _ = pname;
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
                                Icon::new(LucideIcon::Users)
                                    .size(palette.icon(12.0))
                                    .text_color(palette.text_muted),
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
    acp_backends: &[AcpBackendStatus],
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
                let acp_status = (backend != AgentBackend::Native)
                    .then(|| acp_backends.iter().find(|item| item.backend == backend))
                    .flatten();
                let acp_dot_color = acp_status.map(|status| {
                    if status.installed {
                        palette.success
                    } else if status.via_npx_fallback {
                        palette.warning
                    } else {
                        palette.text_muted.opacity(0.45)
                    }
                });
                let availability_hint = acp_status.map(|status| {
                    if status.installed {
                        tr(locale, "Detected locally", "本地已检测")
                    } else if status.via_npx_fallback {
                        tr(locale, "Available via npx", "可通过 npx 运行")
                    } else {
                        tr(locale, "CLI not detected locally", "本地未检测到 CLI")
                    }
                });
                let tip = match availability_hint {
                    Some(avail) => format!(
                        "{} · {} ({avail})",
                        backend.display_name(),
                        backend.command_summary()
                    ),
                    None => format!("{} · {}", backend.display_name(), backend.command_summary()),
                };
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
                        let backend_changed = backend != prev_backend;
                        if !is_editing && backend_changed {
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
                            if backend_changed {
                                i.set_value("", window, cx);
                            }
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
                                if backend_changed {
                                    m.model_id = None;
                                }
                                if backend != AgentBackend::Native {
                                    m.read_only = false;
                                }
                                m.error = None;
                            }
                            if backend != AgentBackend::Native {
                                s.probe_acp_models_for_backend(backend, false, cx);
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
                    .when_some(acp_dot_color, |chip, dot_color| {
                        chip.child(div().flex_shrink_0().size(px(5.0)).rounded_full().bg(dot_color))
                    })
                    .test_support()
            }),
        ))
        .into_any_element()
}

pub(super) struct MemberModelChoice {
    pub id: String,
    pub label: String,
    pub source_tag: Option<String>,
    pub tooltip: String,
}

pub(super) struct MemberModelSectionState<'a> {
    pub backend: AgentBackend,
    pub current_model_val: &'a str,
    pub choices: Vec<MemberModelChoice>,
    pub is_probing_acp: bool,
    pub acp_probe_error: Option<&'a str>,
    pub compact_list: bool,
    pub locale: Locale,
}

#[allow(clippy::too_many_arguments)]
fn render_model_choice_row(
    id: ElementId,
    label: String,
    mono_id: Option<String>,
    source_tag: Option<String>,
    tooltip: Option<String>,
    selected: bool,
    palette: &DesktopPalette,
    on_pick: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> AnyElement {
    h_flex()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .px_2()
        .py_0p5()
        .gap_2()
        .items_center()
        .justify_between()
        .rounded(palette.controls.radius_sm)
        .bg(if selected {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| {
            if selected {
                s
            } else {
                s.bg(palette.bg_row_hover)
            }
        })
        .when_some(tooltip, |row, tip| {
            row.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .on_click(move |_, window, cx| on_pick(window, cx))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(palette.fonts.xs)
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if selected {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(label),
                )
                .when_some(mono_id, |left, raw_id| {
                    left.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.fonts.micro)
                            .font_family(palette.mono_font_family)
                            .text_color(palette.text_muted)
                            .child(raw_id),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .when_some(source_tag, |right, tag| {
                    right.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted.opacity(0.85))
                            .child(tag),
                    )
                })
                .when(selected, |right| {
                    right.child(
                        Icon::new(LucideIcon::Check)
                            .size(palette.icon(12.5))
                            .text_color(palette.accent),
                    )
                }),
        )
        .test_support()
        .into_any_element()
}

fn render_model_status_hint(
    app_state: &Entity<AppState>,
    backend: AgentBackend,
    is_probing_acp: bool,
    acp_probe_error: Option<&str>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let backend_name = backend.display_name();
    let is_acp = backend != AgentBackend::Native;
    let st_probe = app_state.clone();
    let (icon, icon_color, message, action_label) = if is_probing_acp {
        (
            LucideIcon::LoaderCircle,
            palette.accent,
            match locale {
                Locale::ZhCn => format!("正在通过本地 ACP 探测 {backend_name} 可用模型…"),
                Locale::EnUs => format!("Probing available {backend_name} models via local ACP…"),
            },
            None,
        )
    } else if let Some(err) = acp_probe_error {
        let short_err: String = err.lines().next().unwrap_or(err).chars().take(90).collect();
        (
            LucideIcon::CircleAlert,
            palette.warning,
            match locale {
                Locale::ZhCn => format!("未能获取 {backend_name} 模型列表：{short_err}"),
                Locale::EnUs => format!("Could not load {backend_name} models: {short_err}"),
            },
            Some(tr(locale, "Retry", "重试")),
        )
    } else if is_acp {
        (
            LucideIcon::Info,
            palette.text_muted,
            match locale {
                Locale::ZhCn => format!(
                    "{backend_name} 暂未返回可选模型列表，可留空使用默认模型或直接输入模型 ID"
                ),
                Locale::EnUs => format!(
                    "No model list returned by {backend_name} yet; leave empty for default or type a model ID"
                ),
            },
            Some(tr(locale, "Probe models", "探测模型")),
        )
    } else {
        (
            LucideIcon::Info,
            palette.text_muted,
            tr(
                locale,
                "No configured models found; leave empty to inherit the thread model",
                "暂无已配置模型，留空将继承会话默认模型",
            )
            .to_owned(),
            None,
        )
    };

    h_flex()
        .id("room-modal-model-status")
        .w_full()
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .gap_2()
        .items_center()
        .justify_between()
        .rounded(palette.controls.radius_md)
        .bg(palette.bg_sidebar)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(Icon::new(icon).size(palette.icon(13.0)).text_color(icon_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(message),
                ),
        )
        .when_some(action_label, |row, lbl| {
            row.child(
                div()
                    .id("room-modal-model-probe-now")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded(palette.controls.radius_sm)
                    .text_size(palette.fonts.micro)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent)
                    .hover(|s| s.bg(palette.bg_row_hover))
                    .on_click(move |_, _, cx| {
                        st_probe.update(cx, |s, cx| {
                            s.probe_acp_models_for_backend(backend, true, cx);
                        });
                    })
                    .child(lbl)
                    .test_support(),
            )
        })
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_model_choice_list(
    app_state: &Entity<AppState>,
    model_in: &Entity<InputState>,
    backend: AgentBackend,
    cur_val: &str,
    filtered: &[MemberModelChoice],
    show_default_row: bool,
    compact_list: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let m_clear = model_in.clone();
    let st_clear = app_state.clone();
    let is_default = cur_val.is_empty();
    let list_max_h = if compact_list { px(88.0) } else { px(136.0) };
    let default_desc = if backend != AgentBackend::Native {
        match locale {
            Locale::ZhCn => format!("使用 {} 默认模型", backend.short_label()),
            Locale::EnUs => format!("Use {} default", backend.short_label()),
        }
    } else {
        tr(locale, "Inherit thread model", "继承会话模型").to_owned()
    };
    let custom_hint = match locale {
        Locale::ZhCn => format!("保存时将使用自定义模型 ID：{cur_val}"),
        Locale::EnUs => format!("Will use custom model ID: {cur_val}"),
    };
    div()
        .id("room-modal-model-list")
        .w_full()
        .min_w_0()
        .rounded(palette.controls.radius_md)
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .overflow_hidden()
        .child(
            v_flex()
                .id("room-modal-model-list-scroll")
                .w_full()
                .min_w_0()
                .max_h(list_max_h)
                .overflow_y_scrollbar()
                .p_1()
                .gap(px(1.5))
                .when(show_default_row, |list| {
                    list.child(render_model_choice_row(
                        "room-modal-model-inherit".into(),
                        tr(locale, "Default", "默认").to_owned(),
                        None,
                        Some(default_desc),
                        None,
                        is_default,
                        palette,
                        move |window, cx| {
                            m_clear.update(cx, |i, cx| i.set_value("", window, cx));
                            st_clear.update(cx, |s, cx| {
                                if let Some(m) = s.store.room_member_modal.as_mut() {
                                    m.model_id = None;
                                }
                                cx.notify();
                            });
                        },
                    ))
                })
                .children(filtered.iter().map(|choice| {
                    let active = cur_val.eq_ignore_ascii_case(&choice.id);
                    let m_pick = model_in.clone();
                    let st_pick = app_state.clone();
                    let mid_click = choice.id.clone();
                    let mono_id =
                        (!choice.label.eq_ignore_ascii_case(&choice.id)).then(|| choice.id.clone());
                    render_model_choice_row(
                        ElementId::Name(format!("room-modal-model-pick-{}", choice.id).into()),
                        choice.label.clone(),
                        mono_id,
                        choice.source_tag.clone(),
                        (!choice.tooltip.is_empty()).then(|| choice.tooltip.clone()),
                        active,
                        palette,
                        move |window, cx| {
                            let picked = mid_click.clone();
                            m_pick.update(cx, |i, cx| i.set_value(picked.clone(), window, cx));
                            st_pick.update(cx, |s, cx| {
                                if let Some(m) = s.store.room_member_modal.as_mut() {
                                    m.model_id = Some(picked);
                                }
                                cx.notify();
                            });
                        },
                    )
                }))
                .when(filtered.is_empty() && !cur_val.is_empty(), |list| {
                    list.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(custom_hint),
                    )
                }),
        )
        .test_support()
        .into_any_element()
}

fn render_model_refresh_button(
    app_state: &Entity<AppState>,
    backend: AgentBackend,
    is_probing_acp: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_refresh = app_state.clone();
    h_flex()
        .id("room-modal-model-refresh")
        .cursor_pointer()
        .px_1p5()
        .py_0p5()
        .gap_1()
        .items_center()
        .rounded(palette.controls.radius_sm)
        .text_size(palette.fonts.micro)
        .text_color(if is_probing_acp {
            palette.accent
        } else {
            palette.text_muted
        })
        .hover(|s| s.bg(palette.bg_row_hover).text_color(palette.text_primary))
        .on_click(move |_, _, cx| {
            if !is_probing_acp {
                st_refresh.update(cx, |s, cx| {
                    s.probe_acp_models_for_backend(backend, true, cx);
                });
            }
        })
        .child(
            Icon::new(if is_probing_acp {
                LucideIcon::LoaderCircle
            } else {
                LucideIcon::RefreshCw
            })
            .size(palette.icon(11.5)),
        )
        .child(if is_probing_acp {
            tr(locale, "Probing…", "探测中…")
        } else {
            tr(locale, "Refresh", "刷新")
        })
        .test_support()
        .into_any_element()
}

pub(super) fn render_model_section(
    app_state: &Entity<AppState>,
    model_in: &Entity<InputState>,
    state: MemberModelSectionState<'_>,
    palette: &DesktopPalette,
) -> AnyElement {
    let MemberModelSectionState {
        backend,
        current_model_val,
        choices,
        is_probing_acp,
        acp_probe_error,
        compact_list,
        locale,
    } = state;
    let cur_val = current_model_val.trim().to_owned();
    let cur_lower = cur_val.to_ascii_lowercase();
    let is_acp = backend != AgentBackend::Native;
    let total_choices = choices.len();
    let exact_match =
        cur_val.is_empty() || choices.iter().any(|c| c.id.eq_ignore_ascii_case(&cur_val));
    let filtered: Vec<MemberModelChoice> = if exact_match {
        choices
    } else {
        choices
            .into_iter()
            .filter(|c| {
                c.id.to_ascii_lowercase().contains(&cur_lower)
                    || c.label.to_ascii_lowercase().contains(&cur_lower)
                    || c.source_tag
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains(&cur_lower))
            })
            .collect()
    };
    let show_default_row =
        exact_match || "default".contains(&cur_lower) || "默认".contains(&cur_val);
    let count_hint = if total_choices == 0 {
        None
    } else if exact_match {
        Some(match locale {
            Locale::ZhCn => format!("{total_choices} 个可选"),
            Locale::EnUs => format!("{total_choices} available"),
        })
    } else {
        Some(format!("{} / {total_choices}", filtered.len()))
    };

    v_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(render_field_label(
                            tr(locale, "Model (Optional)", "指定模型（可选）"),
                            palette,
                        ))
                        .when_some(count_hint, |left, hint| {
                            left.child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(hint),
                            )
                        }),
                )
                .when(is_acp, |hdr| {
                    hdr.child(render_model_refresh_button(
                        app_state,
                        backend,
                        is_probing_acp,
                        locale,
                        palette,
                    ))
                }),
        )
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
        .when(total_choices > 0, |col| {
            col.child(render_model_choice_list(
                app_state,
                model_in,
                backend,
                &cur_val,
                &filtered,
                show_default_row,
                compact_list,
                locale,
                palette,
            ))
        })
        .when(total_choices == 0, |col| {
            col.child(render_model_status_hint(
                app_state,
                backend,
                is_probing_acp,
                acp_probe_error,
                locale,
                palette,
            ))
        })
        .into_any_element()
}

pub(super) fn render_effort_selector_section(
    app_state: &Entity<AppState>,
    current_effort: Option<ReasoningEffort>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let options: [(Option<ReasoningEffort>, &'static str, &'static str); 5] = [
        (
            None,
            "default",
            tr(locale, "Default", "默认"),
        ),
        (
            Some(ReasoningEffort::Low),
            "low",
            ReasoningEffort::Low.label_for(locale),
        ),
        (
            Some(ReasoningEffort::Medium),
            "medium",
            ReasoningEffort::Medium.label_for(locale),
        ),
        (
            Some(ReasoningEffort::High),
            "high",
            ReasoningEffort::High.label_for(locale),
        ),
        (
            Some(ReasoningEffort::Max),
            "max",
            ReasoningEffort::Max.label_for(locale),
        ),
    ];

    v_flex()
        .w_full()
        .gap_1p5()
        .child(render_field_label(
            tr(locale, "Reasoning effort (optional)", "推理强度（可选）"),
            palette,
        ))
        .child(h_flex().w_full().flex_wrap().gap_1p5().children(
            options.into_iter().map(|(effort, key, label)| {
                let selected = current_effort == effort;
                let st = app_state.clone();
                h_flex()
                    .id(ElementId::Name(format!("room-modal-effort-{key}").into()))
                    .cursor_pointer()
                    .px_2p5()
                    .py_1()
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
                    .on_click(move |_, _, cx| {
                        st.update(cx, |s, cx| {
                            if let Some(m) = s.store.room_member_modal.as_mut() {
                                m.reasoning_effort = effort;
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        inline_label(label, palette.fonts.xs, palette)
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
                    "Room Lead (orchestrator and initial recipient)",
                    "设为房间 Lead（团队编排成员，默认优先作为发送目标）",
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
