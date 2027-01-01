use super::*;
use std::rc::Rc;

/// Secondary actions keep their geometry and remain reachable by Tab/Enter.
fn turn_action(
    id: String,
    group: SharedString,
    icon: LucideIcon,
    label: &'static str,
    palette: &DesktopPalette,
    activate: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let activate = Rc::new(activate);
    let mouse = Rc::clone(&activate);
    div()
        .id(ElementId::Name(id.into()))
        .flex()
        .size(palette.controls.compact_h)
        .items_center()
        .justify_center()
        .rounded(palette.controls.radius_sm)
        .opacity(0.0)
        .group_hover(group, |s| s.opacity(1.0))
        .role(gpui_kit::Role::Button)
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .focus(|s| s.opacity(1.0))
        .focus_visible(|s| s.opacity(1.0).bg(palette.bg_row_active))
        .hover(|s| s.bg(palette.bg_row_hover))
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
        .on_click(move |_, window, cx| mouse(window, cx))
        .on_key_down(move |event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                activate(window, cx);
            }
        })
        .child(Icon::new(icon).size(palette.controls.icon_sm).text_color(palette.text_muted))
        .test_support()
}

fn prefill_and_focus_composer_textarea(
    composer_input: &Entity<TextareaState>,
    text: String,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::Focusable as _;

    let line = text.bytes().filter(|&b| b == b'\n').count() as u32;
    let col = text
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    composer_input.update(cx, |inp, cx| {
        inp.set_value(text, window, cx);
        inp.set_cursor_position(gpui_kit::base::input::Position::new(line, col), window, cx);
        inp.focus_handle(cx).focus(window, cx);
    });
}


#[allow(clippy::too_many_arguments)]
pub(super) fn render_user_message(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    id: &str,
    text: &str,
    chips: &[ContextChip],
    target_member_handles: &[String],
    room_config: Option<&RoomConfig>,
    project_root: Option<&str>,
    timestamp: &str,
    search_ctx: Option<&thread_search::ThreadSearchViewContext<'_>>,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let parsed_schedule = crate::domain::parse_scheduled_trigger_prompt(text);
    let display_body = parsed_schedule
        .as_ref()
        .map(|p| p.body.clone())
        .unwrap_or_else(|| text.to_string());
    let copy_user = display_body.clone();
    let copy_btn_text = display_body.clone();
    let edit_msg_id = id.to_string();
    let edit_menu_id = id.to_string();
    let revert_msg_id = id.to_string();
    let st_copy = app_state.clone();
    let st_edit = app_state.clone();
    let st_edit_menu = app_state.clone();
    let inp_edit = composer_input.clone();
    let inp_edit_menu = composer_input.clone();
    let st_revert = app_state.clone();
    let st_revert_menu = app_state.clone();
    let revert_menu_id = id.to_owned();
    let group: SharedString = format!("usr-actions-{id}").into();

    v_flex()
        .id(ElementId::Name(format!("usr-{id}").into()))
        .group(group.clone())
        .w_full()
        .items_end()
        .gap_1()
        .when(!target_member_handles.is_empty(), |col| {
            col.child(
                h_flex()
                    .id(ElementId::Name(format!("usr-targets-{id}").into()))
                    .w_full()
                    .flex_wrap()
                    .justify_end()
                    .items_center()
                    .gap_1()
                    .children(target_member_handles.iter().enumerate().map(|(idx, handle)| {
                        let tag = room_config
                            .and_then(|cfg| cfg.participant_tag_by_handle(handle))
                            .unwrap_or_else(|| ParticipantTag {
                                member_id: handle.clone(),
                                handle: handle.clone(),
                                display_name: handle.clone(),
                                accent_slot: participant_accent_slot(idx),
                            });
                        crate::ui::room::render_participant_badge(
                            &tag,
                            ElementId::Name(format!("usr-target-{id}-{handle}").into()),
                            false,
                            palette,
                        )
                    }))
                    .test_support(),
            )
        })
        .child(
            // Keep the bubble directly inside `v_flex().items_end()` (avoid an `h_flex()` row
            // wrapper): with `TextView::markdown`, `h_flex()` main-axis shrinking traps Taffy's
            // retained layout at the narrowest historical width when widening back out.
            v_flex()
                .id(ElementId::Name(format!("usr-bubble-{id}").into()))
                .max_w(px(600.0))
                .min_w_0()
                .px_4()
                .py_3()
                .gap_2()
                .rounded_2xl()
                .bg(palette.bg_message_user)
                .border_1()
                .border_color(palette.border_subtle)
                .when(!chips.is_empty(), |this| {
                    this.child(h_flex().flex_wrap().items_center().gap_1p5().children(chips.iter().map(|chip| {
                        let resolved = crate::ui::composer::attachments::resolve_attachment_path(
                            &chip.detail,
                            project_root,
                        );
                        let chip_click = chip.clone();
                        let st_preview = app_state.clone();
                        if chip.is_image() {
                            let fb_bg = palette.bg_surface;
                            let fb_fg = palette.text_muted;
                            let fb_sz = palette.icon(18.0);
                            let tip_label = crate::ui::composer::attachments::format_image_hover_tooltip(
                                chip,
                                resolved.as_deref(),
                            );
                            let thumb_el: AnyElement = if let Some(path) = resolved {
                                img(path)
                                    .size(px(50.0))
                                    .aspect_square()
                                    .rounded_lg()
                                    .object_fit(ObjectFit::Cover)
                                    .with_fallback(move || {
                                        div()
                                            .size(px(50.0))
                                            .rounded_lg()
                                            .bg(fb_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(LucideIcon::FileImage)
                                                    .size(fb_sz)
                                                    .text_color(fb_fg),
                                            )
                                            .into_any_element()
                                    })
                                    .into_any_element()
                            } else {
                                div()
                                    .size(px(50.0))
                                    .rounded_lg()
                                    .bg(fb_bg)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(LucideIcon::FileImage)
                                            .size(fb_sz)
                                            .text_color(fb_fg),
                                    )
                                    .into_any_element()
                            };
                            div()
                                .id(ElementId::Name(format!("usr-att-{id}-{}", chip.id).into()))
                                .size(px(52.0))
                                .flex_shrink_0()
                                .overflow_hidden()
                                .rounded_lg()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border)
                                .hover(|s| s.border_color(palette.accent))
                                .cursor_pointer()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip_label.clone()).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    let target = chip_click.clone();
                                    st_preview.update(cx, |s, cx| {
                                        s.store.open_attachment_preview(target, None);
                                        cx.notify();
                                    });
                                })
                                .child(thumb_el)
                                .test_support()
                                .into_any_element()
                        } else {
                            let icon = crate::ui::composer::attachments::attachment_icon_for_path(
                                resolved.as_deref(),
                                chip,
                            );
                            let is_web = chip.kind == ContextChipKind::WebPage
                                && validate_web_url(&chip.detail).is_ok();
                            let can_preview = match chip.kind {
                                ContextChipKind::File => true,
                                ContextChipKind::Asset if resolved.is_some() => true,
                                _ => resolved.is_some(),
                            };
                            let web_url = chip.detail.clone();
                            let st_web = app_state.clone();
                            h_flex()
                                .id(ElementId::Name(format!("usr-att-{id}-{}", chip.id).into()))
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py(px(2.0))
                                .rounded_md()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border)
                                .when(is_web, |el| {
                                    let tip = web_url.clone();
                                    el.cursor_pointer()
                                        .hover(|s| s.border_color(palette.accent))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip.clone()).build(window, cx)
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_web.update(cx, |s, cx| {
                                                let _ = s.store.open_web_url(
                                                    &web_url,
                                                    OpenWebTabMode::ReuseMatchingUrl,
                                                );
                                                cx.notify();
                                            });
                                        })
                                })
                                .when(!is_web && can_preview, |el| {
                                    el.cursor_pointer()
                                        .hover(|s| s.border_color(palette.accent))
                                        .on_click(move |_, _, cx| {
                                            let target = chip_click.clone();
                                            st_preview.update(cx, |s, cx| {
                                                s.store.open_attachment_preview(target, None);
                                                cx.notify();
                                            });
                                        })
                                })
                                .child(
                                    Icon::new(icon)
                                        .size(palette.icon(11.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    inline_label(chip.label.clone(), palette.fs(11.5), palette)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.accent),
                                )
                                .when(!chip.detail.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .text_size(palette.fs(10.0))
                                            .text_color(palette.text_muted)
                                            .max_w(px(220.0))
                                            .truncate()
                                            .child(chip.detail.clone()),
                                    )
                                })
                                .test_support()
                                .into_any_element()
                        }
                    })))
                })
                .when_some(parsed_schedule, |this, sched| {
                    let meta = match sched.timestamp {
                        Some(ts) => format!(
                            "{} · {ts} · {}",
                            tr(locale, "Scheduled", "定时触发"),
                            sched.title
                        ),
                        None => format!(
                            "{} · {}",
                            tr(locale, "Scheduled", "定时触发"),
                            sched.title
                        ),
                    };
                    this.child(
                        h_flex()
                            .id(ElementId::Name(format!("usr-sched-badge-{id}").into()))
                            .items_center()
                            .gap_1()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.accent)
                            .child(
                                Icon::new(LucideIcon::CalendarClock)
                                    .size(palette.icon(11.0))
                                    .text_color(palette.accent),
                            )
                            .child(
                                inline_label(meta, palette.fonts.micro, palette)
                                    .min_w_0()
                                    .truncate(),
                            )
                            .test_support(),
                    )
                })
                .when(!display_body.trim().is_empty(), |this| {
                    let body_el: AnyElement = if let Some(ctx) = search_ctx {
                        let hl = ctx.for_target(
                            id,
                            crate::state::app_state::ThreadSearchTarget::UserBody,
                        );
                        render_searchable_plain_markdown(
                            app_state,
                            &format!("usr-sel-{id}"),
                            display_body.to_string(),
                            palette.fonts.body,
                            palette.prose_body_fg(),
                            gpui_kit::relative(1.58),
                            hl,
                            ctx.scroll_handle,
                            palette,
                            window,
                            cx,
                        )
                        .into_any_element()
                    } else {
                        let pal = *palette;
                        let tbl_scope = format!("usr-sel-{id}");
                        TextView::markdown(
                            ElementId::Name(format!("usr-sel-{id}").into()),
                            display_body.to_string(),
                        )
                        .selectable(true)
                        .style(markdown_text_view_style(palette))
                        .inline_code_style(markdown_inline_code_refinement(
                            palette.fonts.body,
                            palette,
                        ))
                        .blockquote_style(markdown_blockquote_refinement(palette))
                        .line_height(gpui_kit::relative(1.58))
                        .text_size(palette.fonts.body)
                        .text_color(palette.prose_body_fg())
                        .table_actions(move |table, window, cx| {
                            table_scroll::render_markdown_table_footer(
                                &tbl_scope, table, None, &pal, window, cx,
                            )
                        })
                        .into_any_element()
                    };
                    this.child(body_el)
                })
                .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    let msg = copy_user.clone();
                    let menu = ContextMenuBuilder::new("user-msg-menu").item(
                        "user-copy-msg",
                        tr(locale, "Copy", "复制"),
                        Some(LucideIcon::Copy),
                        move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(msg.clone()));
                        },
                    );
                    let st_ed = st_edit_menu.clone();
                    let inp_ed = inp_edit_menu.clone();
                    let ed_id = edit_menu_id.clone();
                    let menu = menu.item(
                        "user-edit-msg",
                        tr(locale, "Edit", "编辑"),
                        Some(LucideIcon::Pencil),
                        move |window, cx| {
                            let reverted =
                                st_ed.update(cx, |s, cx| s.edit_user_message(&ed_id, cx));
                            if let Some(rev) = reverted {
                                prefill_and_focus_composer_textarea(
                                    &inp_ed, rev.text, window, cx,
                                );
                            }
                        },
                    );
                    let st = st_revert_menu.clone();
                    let id = revert_menu_id.clone();
                    let menu = menu.item(
                        "user-revert-msg",
                        tr(locale, "Undo to this point", "回退到此处"),
                        Some(LucideIcon::Undo2),
                        move |_, cx| {
                            st.update(cx, |s, cx| {
                                s.store.request_undo_to_user_message(&id);
                                cx.notify();
                            });
                        },
                    );
                    open_context_menu(&st_copy, ev.position, menu, window, cx);
                })
                .test_support(),
        )
        // Secondary metadata is available without competing with message content.
        .child(
            h_flex()
                .pr_1()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .opacity(0.0)
                        .group_hover(group.clone(), |s| s.opacity(1.0))
                        .child(message_time::clock_label(timestamp)),
                )
                .child(
                    crate::ui::controls::QuietCopyIcon::new(
                        format!("usr-copy-btn-{id}"),
                        copy_btn_text,
                        tr(locale, "Copy prompt", "复制提示词"),
                        palette,
                    )
                    .reveal_on_group(group.clone()),
                )
                .child(turn_action(
                    format!("turn-edit-{id}"),
                    group.clone(),
                    LucideIcon::Pencil,
                    tr(locale, "Edit", "编辑"),
                    palette,
                    move |window, cx| {
                        let reverted =
                            st_edit.update(cx, |s, cx| s.edit_user_message(&edit_msg_id, cx));
                        if let Some(rev) = reverted {
                            prefill_and_focus_composer_textarea(&inp_edit, rev.text, window, cx);
                        }
                    },
                ))
                .child(turn_action(
                    format!("usr-revert-btn-{id}"),
                    group,
                    LucideIcon::Undo2,
                    tr(locale, "Undo to this point", "回退到此处"),
                    palette,
                    move |_, cx| {
                        st_revert.update(cx, |s, cx| {
                            s.store.request_undo_to_user_message(&revert_msg_id);
                            cx.notify();
                        });
                    },
                )),
        )
}

/// Renders a right-aligned user message bubble visually identical to `render_user_message`
/// for docked/private conversations (with optional subtle badge above for mid-flight steers,
/// selectable markdown at `palette.fonts.body`, hover clock + Copy button, and right-click Copy).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_simple_user_bubble(
    app_state: &Entity<AppState>,
    id: &str,
    text: &str,
    timestamp: &str,
    top_badge: Option<(&'static str, bool)>,
    max_width: f32,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    let copy_user = text.to_owned();
    let copy_btn_text = text.to_owned();
    let menu_id = format!("insp-user-msg-menu-{id}");
    let st_copy = app_state.clone();
    let group: SharedString = format!("insp-usr-actions-{id}").into();
    let is_warn = top_badge.is_some_and(|(_, warn)| warn);

    v_flex()
        .id(ElementId::Name(format!("insp-usr-{id}").into()))
        .group(group.clone())
        .w_full()
        .items_end()
        .gap_1()
        .when_some(top_badge, |col, (label, warn)| {
            col.child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded(palette.controls.radius_sm)
                            .bg(if warn {
                                palette.warning_soft
                            } else {
                                palette.accent_soft
                            })
                            .text_size(palette.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(if warn {
                                palette.warning
                            } else {
                                palette.accent
                            })
                            .child(label),
                    ),
            )
        })
        .child(
            v_flex()
                .id(ElementId::Name(format!("insp-usr-bubble-{id}").into()))
                .max_w(px(max_width))
                .min_w_0()
                .px_4()
                .py_3()
                .rounded_2xl()
                .bg(if is_warn {
                    palette.warning_soft
                } else {
                    palette.bg_message_user
                })
                .border_1()
                .border_color(if is_warn {
                    palette.warning.opacity(0.5)
                } else {
                    palette.border_subtle
                })
                .child({
                    let pal = *palette;
                    let tbl_scope = format!("insp-usr-sel-{id}");
                    TextView::markdown(
                        ElementId::Name(format!("insp-usr-sel-{id}").into()),
                        text.to_owned(),
                    )
                    .selectable(true)
                    .style(markdown_text_view_style(palette))
                    .inline_code_style(markdown_inline_code_refinement(palette.fonts.body, palette))
                    .blockquote_style(markdown_blockquote_refinement(palette))
                    .line_height(gpui_kit::relative(1.58))
                    .text_size(palette.fonts.body)
                    .text_color(palette.prose_body_fg())
                    .table_actions(move |table, window, cx| {
                        table_scroll::render_markdown_table_footer(
                            &tbl_scope, table, None, &pal, window, cx,
                        )
                    })
                })
                .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    let msg = copy_user.clone();
                    let menu = ContextMenuBuilder::new(menu_id.clone())
                        .item(
                            "insp-user-copy-msg",
                            tr(locale, "Copy", "复制"),
                            Some(LucideIcon::Copy),
                            move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    msg.clone(),
                                ));
                            },
                        );
                    open_context_menu(&st_copy, ev.position, menu, window, cx);
                })
                .test_support(),
        )
        .child(
            h_flex()
                .pr_1()
                .items_center()
                .gap_1()
                .when(!timestamp.trim().is_empty(), |row| {
                    row.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .opacity(0.0)
                            .group_hover(group.clone(), |s| s.opacity(1.0))
                            .child(message_time::clock_label(timestamp)),
                    )
                })
                .child(
                    crate::ui::controls::QuietCopyIcon::new(
                        format!("insp-usr-copy-btn-{id}"),
                        copy_btn_text,
                        tr(locale, "Copy prompt", "复制提示词"),
                        palette,
                    )
                    .reveal_on_group(group),
                ),
        )
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_session_handoff_card(
    app_state: &Entity<AppState>,
    id: &str,
    from_backend: AgentBackend,
    to_backend: AgentBackend,
    source_title: &str,
    message_count: usize,
    turn_count: usize,
    payload: &str,
    status: HandoffStatus,
    timestamp: &str,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let toggle_id = id.to_owned();
    let copy_payload = payload.to_owned();
    let st_toggle = app_state.clone();

    let (status_fg, status_bg, stripe_color) = match status {
        HandoffStatus::Pending => (
            palette.status_running,
            palette.accent_soft,
            palette.status_running,
        ),
        HandoffStatus::Delivered => (palette.success, palette.success_soft, palette.accent),
        HandoffStatus::Failed => (palette.danger, palette.danger_soft, palette.danger),
    };

    let meta_summary = match locale {
        Locale::ZhCn => format!("{source_title} · {message_count} 条消息 / {turn_count} 轮"),
        Locale::EnUs => format!("{source_title} · {message_count} msgs / {turn_count} turns"),
    };

    let card_inner_r = crate::ui::controls::surface_card_inner_radius(palette);
    h_flex()
        .id(ElementId::Name(format!("handoff-card-{id}").into()))
        .w_full()
        .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
        .overflow_hidden()
        .child(
            div()
                .w(px(3.0))
                .flex_shrink_0()
                .rounded_tl(card_inner_r)
                .rounded_bl(card_inner_r)
                .bg(stripe_color),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("handoff-toggle-{id}").into()))
                        .cursor_pointer()
                        .px_3p5()
                        .py_2p5()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .hover(|s| s.bg(palette.bg_row_hover.opacity(0.65)))
                        .on_click(move |_, _, cx| {
                            let tid = toggle_id.clone();
                            st_toggle.update(cx, |s, cx| {
                                s.store.toggle_handoff_expanded(&tid);
                                cx.notify();
                            });
                        })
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
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(LucideIcon::ArrowRightLeft)
                                                        .size(palette.icon(13.5))
                                                        .text_color(palette.accent),
                                                )
                                                .child(
                                                    inline_label(
                                                        tr(
                                                            locale,
                                                            "Session handoff",
                                                            "对话交接",
                                                        ),
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .px_2()
                                                .py(px(2.0))
                                                .rounded_md()
                                                .bg(palette.bg_canvas)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(render_agent_runtime_icon(
                                                    from_backend,
                                                    palette.icon(13.0),
                                                    palette,
                                                ))
                                                .child(
                                                    inline_label(
                                                        from_backend.display_name(),
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_secondary),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_muted)
                                                        .child("→"),
                                                )
                                                .child(render_agent_runtime_icon(
                                                    to_backend,
                                                    palette.icon(13.0),
                                                    palette,
                                                ))
                                                .child(
                                                    inline_label(
                                                        to_backend.display_name(),
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(meta_summary),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("handoff-status-{id}").into(),
                                        ))
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded_md()
                                        .bg(status_bg)
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(status_fg)
                                        .child(status.label_for(locale))
                                        .test_support(),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(timestamp.to_owned()),
                                )
                                .child(
                                    Icon::new(if expanded {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(palette.icon(13.0))
                                    .text_color(palette.text_muted),
                                ),
                        )
                        .test_support(),
                )
                .when(expanded, |col| {
                    col.child(motion::animate_expand_reveal(
                        v_flex()
                            .id(ElementId::Name(format!("handoff-body-{id}").into()))
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .bg(palette.bg_code)
                            .rounded_br(card_inner_r)
                            .px_3p5()
                            .py_3()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Compressed handoff summary",
                                                "压缩交接摘要",
                                            )),
                                    )
                                    .child(
                                        crate::ui::controls::QuietCopyButton::new(
                                            format!("handoff-copy-{id}"),
                                            t(locale, UiText::ActionCopy),
                                            copy_payload,
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        ),
                                    ),
                            )
                            .child({
                                let pal = *palette;
                                let tbl_scope = format!("handoff-md-{id}");
                                TextView::markdown(
                                    ElementId::Name(format!("handoff-md-{id}").into()),
                                    payload.to_owned(),
                                )
                                .selectable(true)
                                .style(markdown_text_view_style(palette))
                                .inline_code_style(markdown_inline_code_refinement(palette.fonts.xs, palette))
                                .blockquote_style(markdown_blockquote_refinement(palette))
                                .line_height(gpui_kit::relative(1.58))
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .table_actions(move |table, window, cx| {
                                    table_scroll::render_markdown_table_footer(
                                        &tbl_scope, table, None, &pal, window, cx,
                                    )
                                })
                            })
                            .test_support(),
                        ElementId::Name(format!("anim-handoff-body-{id}").into()),
                    ))
                }),
        )
        .test_support()
}

fn render_thinking_indicator(palette: &DesktopPalette, pulse_id: Option<ElementId>) -> AnyElement {
    let color = if pulse_id.is_some() {
        palette.accent
    } else {
        palette.text_muted.opacity(0.82)
    };
    let frame = palette.icon(13.0);
    let dot = palette.icon(2.1);
    let gap = palette.icon(1.5);
    let matrix = v_flex()
        .w(frame)
        .h(frame)
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap(gap)
        .children((0..3).map(|_| {
            h_flex()
                .gap(gap)
                .children((0..3).map(|_| div().w(dot).h(dot).rounded_full().bg(color)))
        }));

    if let Some(id) = pulse_id {
        motion::animate_pulse(matrix, id, 0.55, 1300).into_any_element()
    } else {
        matrix.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_thinking_disclosure(
    app_state: &Entity<AppState>,
    turn_id: &str,
    seg_idx: Option<usize>,
    is_primary: bool,
    tb: &ThinkingBlock,
    clean_text: String,
    id_prefix: &str,
    search_bundle: Option<(&thread_search::ThreadSearchViewContext<'_>, &mut Window, &mut App)>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let think_label = if tb.is_active {
        tr(locale, "Thinking", "思考中")
    } else {
        tr(locale, "Reasoning", "思考过程")
    };
    let hdr_id: SharedString = if is_primary {
        format!("{id_prefix}think-hdr-{turn_id}").into()
    } else {
        format!("{id_prefix}think-hdr-{turn_id}-{}", seg_idx.unwrap_or(0)).into()
    };
    let sel_id: SharedString = if is_primary {
        format!("{id_prefix}think-sel-{turn_id}").into()
    } else {
        format!("{id_prefix}think-sel-{turn_id}-{}", seg_idx.unwrap_or(0)).into()
    };
    let anim_id: SharedString =
        format!("{id_prefix}anim-think-{turn_id}-{}", seg_idx.unwrap_or(0)).into();
    let body_id: SharedString =
        format!("{id_prefix}think-body-{turn_id}-{}", seg_idx.unwrap_or(0)).into();
    let body_anim_id: SharedString =
        format!("{id_prefix}anim-think-body-{turn_id}-{}", seg_idx.unwrap_or(0)).into();
    let tid = turn_id.to_owned();
    let st_think = app_state.clone();

    v_flex()
        .gap_1()
        .child(
            h_flex()
                .child(
                    h_flex()
                        .id(ElementId::Name(hdr_id))
                        .cursor_pointer()
                        .items_center()
                        .gap_1p5()
                        .px_1()
                        .py_0p5()
                        .rounded_md()
                        .text_size(palette.fonts.sm)
                        .font_weight(if tb.is_active {
                            gpui_kit::FontWeight::MEDIUM
                        } else {
                            gpui_kit::FontWeight::NORMAL
                        })
                        .text_color(if tb.is_active {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        })
                        .hover(|s| {
                            s.bg(palette.bg_row_hover.opacity(0.65))
                                .text_color(palette.text_primary)
                        })
                        .on_click(move |_, _, cx| {
                            let t = tid.clone();
                            st_think.update(cx, |s, cx| {
                                if let Some(idx) = seg_idx {
                                    s.store.toggle_thinking_segment_expanded(&t, idx);
                                } else {
                                    s.store.toggle_thinking_expanded(&t);
                                }
                                cx.notify();
                            });
                        })
                        .when(tb.is_active, |row| {
                            row.child(render_thinking_indicator(palette, Some(ElementId::Name(anim_id))))
                        })
                        .child(inline_label(think_label, palette.fonts.sm, palette))
                        .when(!tb.is_active, |row| {
                            row.child(
                                Icon::new(if tb.expanded {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(palette.icon(11.0))
                                .text_color(palette.text_muted.opacity(0.7)),
                            )
                        })
                        .test_support(),
                ),
        )
        .when(tb.expanded, |box_el| {
            let think_el: AnyElement = if let Some((ctx, window, cx)) = search_bundle {
                let hl = ctx.for_target(
                    turn_id,
                    crate::state::app_state::ThreadSearchTarget::AssistantThinking { seg_idx },
                );
                render_searchable_plain_markdown(
                    app_state,
                    sel_id.as_ref(),
                    clean_text,
                    palette.fonts.sm,
                    palette.text_secondary,
                    gpui_kit::relative(1.55),
                    hl,
                    ctx.scroll_handle,
                    palette,
                    window,
                    cx,
                )
                .into_any_element()
            } else {
                let pal = *palette;
                let tbl_scope = sel_id.to_string();
                TextView::markdown(ElementId::Name(sel_id), clean_text)
                    .selectable(true)
                    .style(markdown_text_view_style(palette))
                    .inline_code_style(markdown_inline_code_refinement(palette.fonts.sm, palette))
                    .blockquote_style(markdown_blockquote_refinement(palette))
                    .line_height(gpui_kit::relative(1.55))
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_secondary)
                    .table_actions(move |table, window, cx| {
                        table_scroll::render_markdown_table_footer(
                            &tbl_scope, table, None, &pal, window, cx,
                        )
                    })
                    .into_any_element()
            };
            box_el.child(motion::animate_expand_reveal(
                div()
                    .id(ElementId::Name(body_id))
                    .w_full()
                    .min_w_0()
                    .ml(px(8.0))
                    .pl_3()
                    .py_0p5()
                    .border_l_1()
                    .border_color(palette.border_subtle)
                    .child(think_el)
                    .test_support(),
                ElementId::Name(body_anim_id),
            ))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrevOutlineKind {
    Heading(u8),
    Body,
    Rule,
}

fn normalize_outline_level(level: u8, min_heading_level: Option<u8>) -> u8 {
    match min_heading_level {
        Some(min) if min >= 3 => level.saturating_sub(min - 2).clamp(2, 6),
        _ => level.clamp(1, 6),
    }
}

fn heading_left_indent_px(eff_level: u8) -> f32 {
    match eff_level {
        1 | 2 => 0.0,
        3 => 16.0,
        4 => 32.0,
        _ => 44.0,
    }
}

fn heading_top_gap_px(eff_level: u8, prev: Option<PrevOutlineKind>) -> f32 {
    let Some(prev) = prev else {
        return 0.0;
    };
    match eff_level {
        1 => 22.0,
        2 => match prev {
            PrevOutlineKind::Heading(1) => 14.0,
            PrevOutlineKind::Heading(2) => 18.0,
            PrevOutlineKind::Heading(_) | PrevOutlineKind::Body | PrevOutlineKind::Rule => 24.0,
        },
        3 => match prev {
            PrevOutlineKind::Heading(2) => 12.0,
            PrevOutlineKind::Heading(_) => 14.0,
            PrevOutlineKind::Body => 20.0,
            PrevOutlineKind::Rule => 16.0,
        },
        4 => match prev {
            PrevOutlineKind::Heading(_) => 8.0,
            PrevOutlineKind::Body | PrevOutlineKind::Rule => 14.0,
        },
        _ => match prev {
            PrevOutlineKind::Heading(_) => 6.0,
            PrevOutlineKind::Body | PrevOutlineKind::Rule => 10.0,
        },
    }
}

#[derive(Clone, Copy)]
pub(super) struct HeadingOutlineMeasureContext<'a> {
    pub turn_id: &'a str,
    pub bounds_map: &'a crate::ui::summary_panel::HeadingBoundsMap,
    pub scroll_handle: &'a ScrollHandle,
    pub focused_anchor_key: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn render_markdown_chunk_group(
    app_state: &Entity<AppState>,
    turn_id: &str,
    seg_idx: Option<usize>,
    seg_id: Option<&str>,
    id_prefix: &str,
    markdown: &str,
    project_root: Option<&str>,
    workspace_files: &[String],
    research_source_count: usize,
    max_image_w: f32,
    max_image_h: f32,
    mut search_bundle: Option<(&thread_search::ThreadSearchViewContext<'_>, &mut Window, &mut App)>,
    outline_ctx: Option<HeadingOutlineMeasureContext<'_>>,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let nodes = split_markdown_outline(markdown);
    let min_heading_level = nodes
        .iter()
        .filter_map(|n| match n {
            MarkdownOutlineNode::Heading { level, .. } => Some(*level),
            _ => None,
        })
        .min();
    let st_tbl = app_state.clone();
    let mut children: Vec<AnyElement> = Vec::with_capacity(nodes.len());
    let mut chunk_idx = 0usize;
    let mut prev_kind: Option<PrevOutlineKind> = None;

    for node in nodes {
        match node {
            MarkdownOutlineNode::Heading {
                level,
                markdown: heading_md,
            } => {
                let eff = normalize_outline_level(level, min_heading_level);
                let top_gap = heading_top_gap_px(eff, prev_kind);
                let left_indent = heading_left_indent_px(eff);
                let idx = chunk_idx;
                chunk_idx += 1;

                let md_el: AnyElement = if let Some((ctx, window, cx)) = search_bundle.as_mut() {
                    let hl = ctx.for_target(
                        turn_id,
                        crate::state::app_state::ThreadSearchTarget::AssistantMarkdownChunk {
                            seg_idx,
                            chunk_idx: idx,
                        },
                    );
                    render_searchable_markdown_chunk(
                        &st_tbl,
                        &format!("asst-md-{id_prefix}-{idx}"),
                        heading_md,
                        research_source_count,
                        project_root,
                        workspace_files,
                        palette.fonts.body,
                        palette.prose_body_fg(),
                        gpui_kit::relative(1.58),
                        hl,
                        ctx.scroll_handle,
                        palette,
                        locale,
                        window,
                        cx,
                    )
                    .into_any_element()
                } else {
                    render_selectable_markdown_chunk_with_citations_and_paths(
                        &st_tbl,
                        &format!("asst-md-{id_prefix}-{idx}"),
                        heading_md,
                        research_source_count,
                        project_root,
                        workspace_files,
                        palette.fonts.body,
                        palette.prose_body_fg(),
                        gpui_kit::relative(1.58),
                        palette,
                        locale,
                    )
                    .into_any_element()
                };

                let mut wrapper = div().w_full().min_w_0();
                if top_gap > 0.0 {
                    wrapper = wrapper.pt(px(top_gap));
                }
                if left_indent > 0.0 {
                    wrapper = wrapper.pl(px(left_indent));
                }
                if eff == 2 {
                    wrapper = wrapper.pb_1p5().border_b_1().border_color(
                        palette
                            .border_subtle
                            .opacity(if palette.is_dark { 0.65 } else { 0.85 }),
                    );
                }
                let content_el: AnyElement = if let Some(octx) =
                    outline_ctx.filter(|c| c.turn_id == turn_id && (1..=4).contains(&level))
                {
                    let anchor_key = crate::ui::summary_panel::outline_heading_anchor_key(
                        turn_id, seg_id, idx,
                    );
                    let is_focused = octx.focused_anchor_key == Some(anchor_key.as_str());
                    let anchor_for_canvas = anchor_key.clone();
                    let bounds_map = octx.bounds_map.clone();
                    let scroll_measure = octx.scroll_handle.clone();
                    div()
                        .id(ElementId::Name(format!("outline-anchor-{anchor_key}").into()))
                        .relative()
                        .w_full()
                        .min_w_0()
                        .when(is_focused, |el| {
                            el.rounded_md().bg(palette.accent_soft.opacity(if palette.is_dark {
                                0.42
                            } else {
                                0.55
                            }))
                        })
                        .child(
                            gpui_kit::canvas(
                                move |bounds, _window, _cx| {
                                    let off_y = f32::from(scroll_measure.offset().y);
                                    let content_top = f32::from(bounds.top()) - off_y;
                                    bounds_map
                                        .borrow_mut()
                                        .tops
                                        .insert(anchor_for_canvas.clone(), content_top);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .w(px(1.0))
                            .h(px(1.0)),
                        )
                        .child(md_el)
                        .test_support()
                        .into_any_element()
                } else {
                    md_el
                };
                children.push(wrapper.child(content_el).into_any_element());
                prev_kind = Some(PrevOutlineKind::Heading(eff));
            }
            MarkdownOutlineNode::HorizontalRule => {
                let mut rule = div()
                    .w_full()
                    .py_1()
                    .child(div().w_full().h(px(1.0)).bg(palette.border_subtle));
                if prev_kind.is_some() {
                    rule = rule.mt(px(14.0));
                }
                children.push(rule.into_any_element());
                prev_kind = Some(PrevOutlineKind::Rule);
            }
            MarkdownOutlineNode::SectionBody {
                heading_level,
                segments,
            } => {
                let eff = heading_level.map(|lvl| normalize_outline_level(lvl, min_heading_level));
                let top_gap = match prev_kind {
                    None => 0.0,
                    Some(PrevOutlineKind::Heading(2)) => 8.0,
                    Some(PrevOutlineKind::Heading(_)) => 6.0,
                    Some(PrevOutlineKind::Rule | PrevOutlineKind::Body) => 10.0,
                };

                let mut seg_els: Vec<AnyElement> = Vec::with_capacity(segments.len());
                for seg in segments {
                    let idx = chunk_idx;
                    chunk_idx += 1;
                    let el: AnyElement = match seg {
                        MarkdownSegment::Prose(chunk) => {
                            let md_el: AnyElement =
                                if let Some((ctx, window, cx)) = search_bundle.as_mut() {
                                    let hl = ctx.for_target(
                                        turn_id,
                                        crate::state::app_state::ThreadSearchTarget::AssistantMarkdownChunk {
                                            seg_idx,
                                            chunk_idx: idx,
                                        },
                                    );
                                    render_searchable_markdown_chunk(
                                        &st_tbl,
                                        &format!("asst-md-{id_prefix}-{idx}"),
                                        chunk,
                                        research_source_count,
                                        project_root,
                                        workspace_files,
                                        palette.fonts.body,
                                        palette.prose_body_fg(),
                                        gpui_kit::relative(1.58),
                                        hl,
                                        ctx.scroll_handle,
                                        palette,
                                        locale,
                                        window,
                                        cx,
                                    )
                                    .into_any_element()
                                } else {
                                    render_selectable_markdown_chunk_with_citations_and_paths(
                                        &st_tbl,
                                        &format!("asst-md-{id_prefix}-{idx}"),
                                        chunk,
                                        research_source_count,
                                        project_root,
                                        workspace_files,
                                        palette.fonts.body,
                                        palette.prose_body_fg(),
                                        gpui_kit::relative(1.58),
                                        palette,
                                        locale,
                                    )
                                    .into_any_element()
                                };
                            div().w_full().min_w_0().child(md_el).into_any_element()
                        }
                        MarkdownSegment::CodeBlock { language, code } => {
                            if let Some((ctx, window, cx)) = search_bundle.as_mut() {
                                let hl = ctx.for_target(
                                    turn_id,
                                    crate::state::app_state::ThreadSearchTarget::AssistantCodeBlock {
                                        seg_idx,
                                        chunk_idx: idx,
                                    },
                                );
                                crate::ui::code_view::code_block::render_treesitter_code_card_searchable(
                                    app_state,
                                    &format!("{id_prefix}-{idx}"),
                                    &language,
                                    &code,
                                    hl,
                                    ctx.scroll_handle,
                                    palette,
                                    locale,
                                    window,
                                    cx,
                                )
                            } else {
                                render_treesitter_code_card(
                                    app_state,
                                    &format!("{id_prefix}-{idx}"),
                                    &language,
                                    &code,
                                    highlighter,
                                    palette,
                                    locale,
                                )
                            }
                        }
                        MarkdownSegment::Image { alt, src } => inline_image::render_inline_image_card(
                            app_state,
                            format!("asst-img-{id_prefix}-{idx}"),
                            &alt,
                            &src,
                            project_root,
                            max_image_w,
                            max_image_h,
                            palette,
                            locale,
                        ),
                        MarkdownSegment::Table { .. } => div().into_any_element(),
                    };
                    seg_els.push(el);
                }

                let inner = v_flex().w_full().min_w_0().gap_2p5().children(seg_els);
                let section_el = match eff {
                    None | Some(1) => inner,
                    Some(2) => inner.pl(px(16.0)),
                    Some(3) => inner.pl(px(30.0)),
                    Some(4) => inner.pl(px(44.0)),
                    Some(_) => inner.pl(px(54.0)),
                };

                let mut outer = div().w_full().min_w_0().child(section_el);
                if top_gap > 0.0 {
                    outer = outer.pt(px(top_gap));
                }
                children.push(outer.into_any_element());
                prev_kind = Some(PrevOutlineKind::Body);
            }
        }
    }

    v_flex().w_full().min_w_0().children(children)
}

#[derive(Clone, Debug)]
pub(crate) struct AssistantTurnRenderOptions<'a> {
    pub id_prefix: &'a str,
    pub show_fork_action: bool,
    pub max_image_w: f32,
    pub max_image_h: f32,
    pub expanded_process_folds: Option<std::collections::HashSet<String>>,
}

impl Default for AssistantTurnRenderOptions<'static> {
    fn default() -> Self {
        Self {
            id_prefix: "",
            show_fork_action: true,
            max_image_w: 560.0,
            max_image_h: 380.0,
            expanded_process_folds: None,
        }
    }
}

pub(super) struct AnchoredInteractionsView<'a> {
    pub items: &'a std::collections::HashMap<String, TimelineItem>,
    pub expanded_resolved_approvals: &'a std::collections::HashSet<String>,
    pub expanded_submitted_ask_users: &'a std::collections::HashSet<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_assistant_turn(
    app_state: &Entity<AppState>,
    id: &str,
    model_id: &str,
    agent_backend: Option<AgentBackend>,
    participant: Option<&ParticipantTag>,
    task_worktree_id: Option<&str>,
    active_thread_id: Option<&str>,
    room_config: Option<&RoomConfig>,
    thinking: Option<ThinkingBlock>,
    work_log: Vec<WorkLogEntry>,
    work_log_collapsed: bool,
    markdown: &str,
    segments: Vec<TurnSegment>,
    project_root: Option<&str>,
    workspace_files: &[String],
    session_changes_card: Option<AnyElement>,
    anchored_interactions: &AnchoredInteractionsView<'_>,
    is_streaming: bool,
    awaiting_action: bool,
    duration_ms: u64,
    tokens_in: u64,
    tokens_out: u64,
    cached_tokens: u64,
    cost_usd: f64,
    research_source_count: usize,
    show_report_cta: bool,
    show_regenerate_action: bool,
    max_image_w: f32,
    search_ctx: Option<&thread_search::ThreadSearchViewContext<'_>>,
    outline_ctx: Option<HeadingOutlineMeasureContext<'_>>,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let expanded_process_folds = app_state.read(cx).store.expanded_process_folds.clone();
    render_assistant_turn_inner(
        app_state,
        id,
        model_id,
        agent_backend,
        participant,
        task_worktree_id,
        active_thread_id,
        room_config,
        thinking,
        work_log,
        work_log_collapsed,
        markdown,
        segments,
        project_root,
        workspace_files,
        session_changes_card,
        Some(anchored_interactions),
        is_streaming,
        awaiting_action,
        duration_ms,
        tokens_in,
        tokens_out,
        cached_tokens,
        cost_usd,
        research_source_count,
        show_report_cta,
        show_regenerate_action,
        search_ctx.map(|ctx| (ctx, window, cx)),
        outline_ctx,
        highlighter,
        palette,
        locale,
        AssistantTurnRenderOptions {
            id_prefix: "",
            show_fork_action: true,
            max_image_w: max_image_w.clamp(180.0, 560.0),
            max_image_h: 380.0,
            expanded_process_folds: Some(expanded_process_folds),
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_assistant_turn_with_options(
    app_state: &Entity<AppState>,
    id: &str,
    model_id: &str,
    agent_backend: Option<AgentBackend>,
    participant: Option<&ParticipantTag>,
    task_worktree_id: Option<&str>,
    active_thread_id: Option<&str>,
    room_config: Option<&RoomConfig>,
    thinking: Option<ThinkingBlock>,
    work_log: Vec<WorkLogEntry>,
    work_log_collapsed: bool,
    markdown: &str,
    segments: Vec<TurnSegment>,
    project_root: Option<&str>,
    is_streaming: bool,
    awaiting_action: bool,
    duration_ms: u64,
    tokens_in: u64,
    tokens_out: u64,
    cached_tokens: u64,
    cost_usd: f64,
    research_source_count: usize,
    show_report_cta: bool,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
    opts: AssistantTurnRenderOptions<'_>,
) -> impl IntoElement {
    render_assistant_turn_inner(
        app_state,
        id,
        model_id,
        agent_backend,
        participant,
        task_worktree_id,
        active_thread_id,
        room_config,
        thinking,
        work_log,
        work_log_collapsed,
        markdown,
        segments,
        project_root,
        &[],
        None,
        None,
        is_streaming,
        awaiting_action,
        duration_ms,
        tokens_in,
        tokens_out,
        cached_tokens,
        cost_usd,
        research_source_count,
        show_report_cta,
        false,
        None,
        None,
        highlighter,
        palette,
        locale,
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_assistant_turn_inner(
    app_state: &Entity<AppState>,
    id: &str,
    model_id: &str,
    agent_backend: Option<AgentBackend>,
    participant: Option<&ParticipantTag>,
    task_worktree_id: Option<&str>,
    active_thread_id: Option<&str>,
    room_config: Option<&RoomConfig>,
    thinking: Option<ThinkingBlock>,
    work_log: Vec<WorkLogEntry>,
    work_log_collapsed: bool,
    markdown: &str,
    segments: Vec<TurnSegment>,
    project_root: Option<&str>,
    workspace_files: &[String],
    session_changes_card: Option<AnyElement>,
    anchored_interactions: Option<&AnchoredInteractionsView<'_>>,
    is_streaming: bool,
    awaiting_action: bool,
    duration_ms: u64,
    tokens_in: u64,
    tokens_out: u64,
    cached_tokens: u64,
    cost_usd: f64,
    research_source_count: usize,
    show_report_cta: bool,
    show_regenerate_action: bool,
    mut search_bundle: Option<(&thread_search::ThreadSearchViewContext<'_>, &mut Window, &mut App)>,
    outline_ctx: Option<HeadingOutlineMeasureContext<'_>>,
    highlighter: &SyntaxHighlighter,
    palette: &DesktopPalette,
    locale: Locale,
    opts: AssistantTurnRenderOptions<'_>,
) -> impl IntoElement {
    let pfx = opts.id_prefix;
    let mut thinking = thinking;
    let mut segments = segments;
    if is_streaming && awaiting_action {
        if let Some(thinking) = &mut thinking {
            thinking.is_active = false;
        }
        for segment in &mut segments {
            if let TurnSegment::Thinking(thinking) = segment {
                thinking.is_active = false;
            }
        }
    }
    let copy_text = markdown.to_string();
    let ctx_copy_text = markdown.to_string();
    let ctx_turn_id = id.to_string();
    let ctx_has_work_log = !work_log.is_empty();
    let st_ctx = app_state.clone();
    let action_group: SharedString = format!("{pfx}asst-actions-{id}").into();

    let has_markdown = !markdown.trim().is_empty();
    let has_work_log = !work_log.is_empty();
    let use_segments = !segments.is_empty();
    let cleaned_thinking: Option<(ThinkingBlock, String)> = if use_segments {
        None
    } else {
        thinking.and_then(|tb| {
            let clean = crate::state::sanitize_thinking_text(&tb.text).to_owned();
            (!clean.is_empty()).then_some((tb, clean))
        })
    };
    let work_log_by_id: std::collections::HashMap<&str, &WorkLogEntry> = work_log
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let md_image_paths_cell: std::cell::OnceCell<std::collections::HashSet<std::path::PathBuf>> =
        std::cell::OnceCell::new();
    let has_visible_segment = if use_segments {
        segments.iter().any(|seg| match seg {
            TurnSegment::Thinking(tb) => {
                !crate::state::sanitize_thinking_text(&tb.text).is_empty()
            }
            TurnSegment::ToolGroup { entry_ids, .. } => entry_ids
                .iter()
                .any(|eid| work_log_by_id.contains_key(eid.as_str())),
            TurnSegment::Markdown { text, .. } => !text.trim().is_empty(),
            TurnSegment::Interaction { item_id } => anchored_interactions
                .is_some_and(|view| view.items.contains_key(item_id)),
        })
    } else {
        has_markdown || has_work_log || cleaned_thinking.is_some()
    };
    let show_working_state = is_streaming && !awaiting_action;
    let waiting_first_chunk = show_working_state && !has_visible_segment;
    let active_thinking = show_working_state
        && (if use_segments {
            matches!(segments.last(), Some(TurnSegment::Thinking(tb)) if tb.is_active)
        } else {
            cleaned_thinking.as_ref().is_some_and(|(tb, _)| tb.is_active)
        });
    let active_tool_running =
        is_streaming && work_log.iter().any(|e| e.status == ToolStatus::Running);
    let show_stream_cursor =
        show_working_state && !waiting_first_chunk && !active_thinking && !active_tool_running;

    let participant_header = participant.map(|tag| {
        let wt_pill = task_worktree_id.map(|wt_id| {
            let wt_label = room_config
                .and_then(|cfg| cfg.task_worktrees.iter().find(|w| w.task_id == wt_id))
                .map(|w| {
                    if w.branch.trim().is_empty() {
                        w.task_id.clone()
                    } else {
                        w.branch.clone()
                    }
                })
                .unwrap_or_else(|| wt_id.to_owned());
            (wt_id.to_owned(), wt_label)
        });
        let st_wt = app_state.clone();
        let tid_wt = active_thread_id.map(str::to_owned);
        h_flex()
            .id(ElementId::Name(format!("{pfx}asst-participant-hdr-{id}").into()))
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .pb_0p5()
            .when_some(agent_backend, |row, backend| {
                row.child(render_agent_runtime_icon(
                    backend,
                    palette.icon(13.0),
                    palette,
                ))
            })
            .child(crate::ui::room::render_participant_badge(
                tag,
                ElementId::Name(format!("{pfx}asst-participant-{id}").into()),
                true,
                palette,
            ))
            .when_some(wt_pill, |row, (wt_id, wt_label)| {
                let wt_tip = tr(
                    locale,
                    "Inspect task worktree diff",
                    "查看任务工作树差异",
                );
                row.child(
                    h_flex()
                        .id(ElementId::Name(format!("{pfx}asst-worktree-{id}").into()))
                        .cursor_pointer()
                        .px_1p5()
                        .py(px(1.0))
                        .gap_1()
                        .items_center()
                        .rounded(palette.controls.radius_sm)
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .hover(|s| s.border_color(palette.accent))
                        .tooltip(move |window, cx| Tooltip::new(wt_tip).build(window, cx))
                        .on_click(move |_, _, cx| {
                            if let Some(tid) = tid_wt.clone() {
                                let wt = wt_id.clone();
                                st_wt.update(cx, |s, cx| {
                                    s.select_task_worktree_diff(tid, wt, cx);
                                });
                            }
                        })
                        .child(
                            Icon::new(LucideIcon::GitBranch)
                                .size(palette.icon(10.5))
                                .text_color(palette.accent),
                        )
                        .child(
                            inline_label(wt_label, palette.fonts.micro, palette)
                                .text_color(palette.text_secondary),
                        )
                        .test_support(),
                )
            })
            .test_support()
    });

    let ctx_menu_id = format!("{pfx}asst-turn-{ctx_turn_id}");

    v_flex()
        .id(ElementId::Name(format!("{pfx}asst-{id}").into()))
        .group(action_group.clone())
        .w_full()
        .gap_1p5()
        .when_some(participant_header, gpui_kit::ParentElement::child)
        .on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            let md = ctx_copy_text.clone();
            let st_tog = st_ctx.clone();
            let st_regen_menu = st_ctx.clone();
            let tid = ctx_turn_id.clone();
            let regen_menu_tid = ctx_turn_id.clone();
            let menu = ContextMenuBuilder::new(ctx_menu_id.clone())
                .item_full(
                    "asst-copy-md",
                    tr(locale, "Copy", "复制"),
                    Some(LucideIcon::Copy),
                    None,
                    ContextMenuTone::Default,
                    md.trim().is_empty(),
                    false,
                    move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                    },
                )
                .when(show_regenerate_action && !is_streaming, |m| {
                    m.item(
                        "asst-regen-turn",
                        tr(locale, "Regenerate", "重新生成"),
                        Some(LucideIcon::RotateCw),
                        move |_, cx| {
                            let id = regen_menu_tid.clone();
                            st_regen_menu.update(cx, |s, cx| {
                                s.regenerate_latest_turn_and_stream(&id, cx);
                            });
                        },
                    )
                })
                .when(ctx_has_work_log, |m| {
                    m.item(
                        "asst-toggle-worklog",
                        tr(locale, "Work log", "执行记录"),
                        Some(LucideIcon::Terminal),
                        move |_, cx| {
                            let id = tid.clone();
                            st_tog.update(cx, |s, cx| {
                                s.store.toggle_work_log_collapsed(&id);
                                cx.notify();
                            });
                        },
                    )
                });
            open_context_menu(&st_ctx, ev.position, menu, window, cx);
        })
        // Single quiet waiting status before any real reasoning, tool call, or text arrives
        .when(waiting_first_chunk, |this| {
            this.child(
                h_flex()
                    .id(ElementId::Name(format!("{pfx}stream-status-{id}").into()))
                    .items_center()
                    .gap_1p5()
                    .child(render_thinking_indicator(
                        palette,
                        Some(ElementId::Name(format!("{pfx}anim-wait-{id}").into())),
                    ))
                    .child(
                        inline_label(
                            tr(locale, "Thinking", "思考中"),
                            palette.fonts.body,
                            palette,
                        )
                        .text_color(palette.text_muted),
                    )
                    .test_support(),
            )
        })
        // Chronological interleaved segments with smart process folding:
        // - Consecutive Thinking + ToolGroup runs between prose collapse into ONE cluster row.
        // - Completed turns ending with a final result Markdown collapse all preceding reasoning,
        //   tool calls, and intermediate progress notes into ONE disclosure row above the result.
        .when(use_segments, |this| {
            let empty_folds = std::collections::HashSet::new();
            let expanded_folds = opts.expanded_process_folds.as_ref().unwrap_or(&empty_folds);
            let search_hits_this_turn = search_bundle.as_ref().is_some_and(|(sctx, _, _)| {
                sctx.open
                    && !sctx.query.is_empty()
                    && sctx
                        .results
                        .active_match()
                        .is_some_and(|m| m.item_id == id)
            });

            let visible_segments: Vec<(usize, &TurnSegment)> = segments
                .iter()
                .enumerate()
                .filter(|(_, seg)| match seg {
                    TurnSegment::Thinking(tb) => {
                        !crate::state::sanitize_thinking_text(&tb.text).is_empty()
                    }
                    TurnSegment::ToolGroup { entry_ids, .. } => entry_ids
                        .iter()
                        .any(|eid| work_log_by_id.contains_key(eid.as_str())),
                    TurnSegment::Markdown { text, .. } => !text.trim().is_empty(),
                    TurnSegment::Interaction { item_id } => anchored_interactions
                        .is_some_and(|view| view.items.contains_key(item_id)),
                })
                .collect();

            let mut seen_primary_think = false;
            let mut seen_primary_wl = false;
            let get_md_image_paths = || {
                md_image_paths_cell.get_or_init(|| {
                    let mut paths = std::collections::HashSet::new();
                    for (_, seg) in &visible_segments {
                        if let TurnSegment::Markdown { text, .. } = seg {
                            paths.extend(inline_image::collect_markdown_image_paths(
                                text,
                                project_root,
                            ));
                        }
                    }
                    paths
                })
            };
            let mut render_one = |orig_seg_idx: usize,
                                  seg: &TurnSegment,
                                  needs_md_breathing: bool,
                                  seg_outline_ctx: Option<HeadingOutlineMeasureContext<'_>>,
                                  search_bundle: &mut Option<(
                                      &thread_search::ThreadSearchViewContext<'_>,
                                      &mut Window,
                                      &mut App,
                                  )>|
             -> Option<AnyElement> {
                match seg {
                    TurnSegment::Thinking(tb) => {
                        let clean_text = crate::state::sanitize_thinking_text(&tb.text).to_owned();
                        if clean_text.is_empty() {
                            return None;
                        }
                        let is_primary = !seen_primary_think;
                        seen_primary_think = true;
                        let sb = search_bundle
                            .as_mut()
                            .map(|(ctx, w, c)| (*ctx, &mut **w, &mut **c));
                        Some(
                            render_thinking_disclosure(
                                app_state,
                                id,
                                Some(orig_seg_idx),
                                is_primary,
                                tb,
                                clean_text,
                                pfx,
                                sb,
                                palette,
                                locale,
                            )
                            .into_any_element(),
                        )
                    }
                    TurnSegment::ToolGroup {
                        id: group_id,
                        entry_ids,
                        collapsed,
                    } => {
                        let group_entries: Vec<&WorkLogEntry> = entry_ids
                            .iter()
                            .filter_map(|eid| work_log_by_id.get(eid.as_str()).copied())
                            .collect();
                        if group_entries.is_empty() {
                            return None;
                        }
                        let is_primary = !seen_primary_wl;
                        seen_primary_wl = true;
                        Some(
                            render_tool_group(
                                app_state,
                                id,
                                Some(group_id),
                                is_primary,
                                group_entries,
                                *collapsed,
                                is_streaming && awaiting_action,
                                project_root,
                                get_md_image_paths(),
                                pfx,
                                opts.max_image_w,
                                opts.max_image_h,
                                palette,
                                locale,
                            )
                            .into_any_element(),
                        )
                    }
                    TurnSegment::Markdown { id: seg_id, text } => {
                        if text.trim().is_empty() {
                            return None;
                        }
                        let sb = search_bundle
                            .as_mut()
                            .map(|(ctx, w, c)| (*ctx, &mut **w, &mut **c));
                        Some(
                            div()
                                .w_full()
                                .min_w_0()
                                .when(needs_md_breathing, gpui_kit::Styled::pt_2)
                                .child(render_markdown_chunk_group(
                                    app_state,
                                    id,
                                    Some(orig_seg_idx),
                                    Some(seg_id.as_str()),
                                    &format!("{pfx}{id}-{seg_id}"),
                                    text,
                                    project_root,
                                    workspace_files,
                                    research_source_count,
                                    opts.max_image_w,
                                    opts.max_image_h,
                                    sb,
                                    seg_outline_ctx,
                                    highlighter,
                                    palette,
                                    locale,
                                ))
                                .into_any_element(),
                        )
                    }
                    TurnSegment::Interaction { item_id } => {
                        let view = anchored_interactions?;
                        let item = view.items.get(item_id)?;
                        match item {
                            TimelineItem::ApprovalCard {
                                id: card_id,
                                tier,
                                tool_name,
                                target,
                                preview,
                                reason,
                                resolution: Some(dec),
                                participant,
                            } => Some(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .py_0p5()
                                    .child(render_approval_card_item(
                                        app_state,
                                        card_id,
                                        *tier,
                                        tool_name,
                                        target,
                                        preview,
                                        reason,
                                        Some(*dec),
                                        participant.as_ref(),
                                        false,
                                        false,
                                        view.expanded_resolved_approvals.contains(card_id),
                                        palette,
                                        locale,
                                    ))
                                    .into_any_element(),
                            ),
                            TimelineItem::AskUserCard {
                                id: card_id,
                                question,
                                options,
                                selected_ids,
                                multi_select,
                                custom_note,
                                submitted: true,
                                participant,
                            } => Some(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .py_0p5()
                                    .child(render_ask_user_card(
                                        app_state,
                                        card_id,
                                        question,
                                        options,
                                        selected_ids,
                                        *multi_select,
                                        custom_note,
                                        true,
                                        participant.as_ref(),
                                        view.expanded_submitted_ask_users.contains(card_id),
                                        palette,
                                        locale,
                                    ))
                                    .into_any_element(),
                            ),
                            _ => None,
                        }
                    }
                }
            };

            let display_plan = process_fold::plan_turn_segment_display(
                id,
                &visible_segments,
                &work_log,
                is_streaming,
                expanded_folds,
                locale,
            );
            let mut prev_was_process = false;
            let mut seg_els: Vec<AnyElement> = Vec::with_capacity(display_plan.len());
            for block in display_plan {
                match block {
                    process_fold::SegmentDisplayItem::FullTurnFold {
                        fold_key,
                        prefix_indices,
                        label,
                        has_error,
                    } => {
                        let is_expanded =
                            expanded_folds.contains(&fold_key) || search_hits_this_turn;
                        let mut inner_els: Vec<AnyElement> = Vec::new();
                        if is_expanded {
                            let inner_plan = process_fold::plan_cluster_run(
                                id,
                                &visible_segments,
                                &prefix_indices,
                                &work_log,
                                expanded_folds,
                                locale,
                            );
                            let mut inner_prev_proc = false;
                            for inner_block in inner_plan {
                                match inner_block {
                                    process_fold::SegmentDisplayItem::ProcessCluster {
                                        fold_key: c_key,
                                        first_orig_seg_idx,
                                        visible_indices,
                                        label: c_label,
                                        has_error: c_err,
                                    } => {
                                        let c_exp = expanded_folds.contains(&c_key)
                                            || search_hits_this_turn;
                                        let mut c_children = Vec::new();
                                        if c_exp {
                                            for vi in visible_indices {
                                                let (orig_i, seg) = &visible_segments[vi];
                                                if let Some(el) = render_one(
                                                    *orig_i,
                                                    seg,
                                                    false,
                                                    None,
                                                    &mut search_bundle,
                                                ) {
                                                    c_children.push(el);
                                                }
                                            }
                                        }
                                        inner_els.push(
                                            process_fold::render_process_fold_disclosure(
                                                app_state,
                                                id,
                                                format!("{pfx}proc-cluster-{id}-{first_orig_seg_idx}").into(),
                                                c_key,
                                                false,
                                                c_exp,
                                                c_label,
                                                c_err,
                                                c_children,
                                                palette,
                                            ),
                                        );
                                        inner_prev_proc = true;
                                    }
                                    process_fold::SegmentDisplayItem::Single(vi) => {
                                        let (orig_i, seg) = &visible_segments[vi];
                                        let is_md = matches!(seg, TurnSegment::Markdown { .. });
                                        if let Some(el) = render_one(
                                            *orig_i,
                                            seg,
                                            is_md && inner_prev_proc,
                                            None,
                                            &mut search_bundle,
                                        ) {
                                            inner_els.push(el);
                                        }
                                        inner_prev_proc = !is_md;
                                    }
                                    process_fold::SegmentDisplayItem::FullTurnFold { .. } => {}
                                }
                            }
                        }
                        seg_els.push(process_fold::render_process_fold_disclosure(
                            app_state,
                            id,
                            format!("{pfx}turn-proc-fold-{id}").into(),
                            fold_key,
                            true,
                            is_expanded,
                            label,
                            has_error,
                            inner_els,
                            palette,
                        ));
                        prev_was_process = true;
                    }
                    process_fold::SegmentDisplayItem::ProcessCluster {
                        fold_key,
                        first_orig_seg_idx,
                        visible_indices,
                        label,
                        has_error,
                    } => {
                        let is_expanded =
                            expanded_folds.contains(&fold_key) || search_hits_this_turn;
                        let mut cluster_els = Vec::new();
                        if is_expanded {
                            for vi in visible_indices {
                                let (orig_i, seg) = &visible_segments[vi];
                                if let Some(el) =
                                    render_one(*orig_i, seg, false, None, &mut search_bundle)
                                {
                                    cluster_els.push(el);
                                }
                            }
                        }
                        seg_els.push(process_fold::render_process_fold_disclosure(
                            app_state,
                            id,
                            format!("{pfx}proc-cluster-{id}-{first_orig_seg_idx}").into(),
                            fold_key,
                            false,
                            is_expanded,
                            label,
                            has_error,
                            cluster_els,
                            palette,
                        ));
                        prev_was_process = true;
                    }
                    process_fold::SegmentDisplayItem::Single(vi) => {
                        let (orig_i, seg) = &visible_segments[vi];
                        let is_md = matches!(seg, TurnSegment::Markdown { .. });
                        if let Some(el) = render_one(
                            *orig_i,
                            seg,
                            is_md && prev_was_process,
                            outline_ctx,
                            &mut search_bundle,
                        ) {
                            seg_els.push(el);
                        }
                        prev_was_process = !is_md;
                    }
                }
            }
            this.children(seg_els)
        })
        // Legacy flat turns (saved SQLite turns & presets without `segments`)
        .when(!use_segments, |this| {
            let has_process_prefix = cleaned_thinking.is_some() || has_work_log;
            let think_el = cleaned_thinking.map(|(tb, clean_text)| {
                let sb = search_bundle
                    .as_mut()
                    .map(|(ctx, w, c)| (*ctx, &mut **w, &mut **c));
                render_thinking_disclosure(
                    app_state, id, None, true, &tb, clean_text, pfx, sb, palette, locale,
                )
                .into_any_element()
            });
            let md_el = has_markdown.then(|| {
                let sb = search_bundle
                    .as_mut()
                    .map(|(ctx, w, c)| (*ctx, &mut **w, &mut **c));
                div()
                    .w_full()
                    .min_w_0()
                    .when(has_process_prefix, gpui_kit::Styled::pt_2)
                    .child(render_markdown_chunk_group(
                        app_state,
                        id,
                        None,
                        None,
                        &format!("{pfx}{id}"),
                        markdown,
                        project_root,
                        workspace_files,
                        research_source_count,
                        opts.max_image_w,
                        opts.max_image_h,
                        sb,
                        outline_ctx,
                        highlighter,
                        palette,
                        locale,
                    ))
                    .into_any_element()
            });
            this.when_some(think_el, gpui_kit::ParentElement::child)
                .when(has_work_log, |col| {
                    let entries: Vec<&WorkLogEntry> = work_log.iter().collect();
                    let legacy_img_paths = md_image_paths_cell.get_or_init(|| {
                        if has_markdown {
                            inline_image::collect_markdown_image_paths(markdown, project_root)
                        } else {
                            std::collections::HashSet::new()
                        }
                    });
                    col.child(render_tool_group(
                        app_state,
                        id,
                        None,
                        true,
                        entries,
                        work_log_collapsed,
                        is_streaming && awaiting_action,
                        project_root,
                        legacy_img_paths,
                        pfx,
                        opts.max_image_w,
                        opts.max_image_h,
                        palette,
                        locale,
                    ))
                })
                .when_some(md_el, gpui_kit::ParentElement::child)
        })
        .when(show_stream_cursor, |this| {
            this.child(motion::animate_pulse(
                div().w(px(6.0)).h(px(14.0)).rounded_xs().bg(palette.accent),
                ElementId::Name(format!("{pfx}anim-stream-cur-{id}").into()),
                0.2,
                900,
            ))
        })
        .when(!is_streaming && show_report_cta, |this| {
            let st_open_rep = app_state.clone();
            let st_open_src = app_state.clone();
            this.child(
                h_flex()
                    .id(ElementId::Name(format!("{pfx}turn-research-cta-{id}").into()))
                    .pt_1()
                    .gap_2()
                    .items_center()
                    .child(
                        action_button(
                            ElementId::Name(format!("{pfx}turn-open-report-{id}").into()),
                            tr(locale, "Open Research Report", "打开研究报告"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::FileText))
                        .on_click(move |_, _, cx| {
                            st_open_rep.update(cx, |s, cx| {
                                s.store
                                    .open_research_panel(Some(crate::state::ResearchSubTab::Report));
                                cx.notify();
                            });
                        }),
                    )
                    .when(research_source_count > 0, |row| {
                        row.child(
                            action_button(
                                ElementId::Name(format!("{pfx}turn-open-sources-{id}").into()),
                                match locale {
                                    Locale::ZhCn => format!("查看来源 ({research_source_count})"),
                                    Locale::EnUs => format!("Sources ({research_source_count})"),
                                },
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Globe))
                            .on_click(move |_, _, cx| {
                                st_open_src.update(cx, |s, cx| {
                                    s.store.open_research_panel(Some(
                                        crate::state::ResearchSubTab::Sources,
                                    ));
                                    cx.notify();
                                });
                            }),
                        )
                    })
                    .test_support(),
            )
        })
        .when(!is_streaming, |this| {
            this.when_some(session_changes_card, gpui_kit::ParentElement::child)
        })
        // Minimalist Completed Assistant Footer (hidden during streaming)
        .when(!is_streaming, |this| {
            let st_regen = app_state.clone();
            let regen_turn_id = id.to_string();
            let st_fork = app_state.clone();
            let fork_turn_id = id.to_string();
            let elapsed_label = (duration_ms >= 100)
                .then(|| format!("{:.1}s", duration_ms as f64 / 1000.0));
            let model_clean = model_id.trim();
            let external_acp_default = (model_clean.is_empty())
                .then_some(agent_backend)
                .flatten()
                .filter(|b| *b != AgentBackend::Native);
            let model_display = if let Some(b) = external_acp_default {
                b.short_label().to_owned()
            } else if model_clean.is_empty() {
                tr(locale, "Default model", "默认模型").to_owned()
            } else {
                crate::ui::composer::clean_model_display_label("", model_clean)
            };
            let meta_tooltip = format_turn_meta_tooltip(
                agent_backend,
                model_clean,
                &model_display,
                tokens_in,
                tokens_out,
                cached_tokens,
                cost_usd,
                locale,
            );
            this.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .pt_1p5()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .id(ElementId::Name(format!("{pfx}turn-meta-{id}").into()))
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .overflow_hidden()
                            .items_center()
                            .gap_1p5()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .tooltip(move |window, cx| {
                                Tooltip::new(meta_tooltip.clone()).build(window, cx)
                            })
                            .child(if let Some(b) = external_acp_default {
                                div()
                                    .flex_shrink_0()
                                    .child(crate::ui::brand_icons::render_agent_runtime_icon(
                                        b,
                                        palette.icon(12.0),
                                        palette,
                                    ))
                                    .into_any_element()
                            } else if model_clean.is_empty() {
                                div()
                                    .flex_shrink_0()
                                    .child(
                                        Icon::new(LucideIcon::Cpu)
                                            .size(palette.icon(12.0))
                                            .text_color(palette.text_muted),
                                    )
                                    .into_any_element()
                            } else {
                                let brand = BrandIcon::for_provider_or_model(model_clean);
                                div()
                                    .flex_shrink_0()
                                    .child(render_brand_icon(brand, palette.icon(12.0), palette))
                                    .into_any_element()
                            })
                            .child(
                                inline_label(model_display, palette.fonts.xs, palette)
                                    .min_w_0()
                                    .truncate(),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when_some(elapsed_label, |row, elapsed| {
                                row.child(
                                    div()
                                        .opacity(0.0)
                                        .group_hover(action_group.clone(), |s| s.opacity(1.0))
                                        .child(inline_label(elapsed, palette.fonts.xs, palette)
                                            .text_color(palette.text_muted)),
                                )
                            })
                            .child(
                                crate::ui::controls::QuietCopyIcon::new(
                                    format!("{pfx}copy-turn-{id}"),
                                    copy_text,
                                    t(locale, UiText::ActionCopy),
                                    palette,
                                )
                                .reveal_on_group(action_group.clone()),
                            )
                            .when(show_regenerate_action, |row| {
                                row.child(turn_action(
                                    format!("{pfx}turn-regen-{id}"),
                                    action_group.clone(),
                                    LucideIcon::RotateCw,
                                    tr(locale, "Regenerate", "重新生成"),
                                    palette,
                                    move |_, cx| {
                                        st_regen.update(cx, |s, cx| {
                                            s.regenerate_latest_turn_and_stream(
                                                &regen_turn_id,
                                                cx,
                                            );
                                        });
                                    },
                                ))
                            })
                            .when(opts.show_fork_action, |row| {
                                row.child(turn_action(
                                    format!("{pfx}fork-turn-{id}"),
                                    action_group,
                                    LucideIcon::GitFork,
                                    t(locale, UiText::ActionFork),
                                    palette,
                                    move |_, cx| {
                                        st_fork.update(cx, |s, cx| {
                                            s.store.fork_thread_at_item(&fork_turn_id);
                                            cx.notify();
                                        });
                                    },
                                ))
                            }),
                    ),
            )
        })
        .test_support()
}

fn format_scaled_tokens(value: f64, unit: &str, two_decimals_below_ten: bool) -> String {
    let raw = if value >= 100.0 {
        format!("{value:.0}")
    } else if two_decimals_below_ten && value < 10.0 {
        format!("{value:.2}")
    } else {
        format!("{value:.1}")
    };
    let trimmed = if raw.contains('.') {
        raw.trim_end_matches('0').trim_end_matches('.')
    } else {
        raw.as_str()
    };
    format!("{trimmed}{unit}")
}

fn format_compact_tokens(total: u64) -> String {
    if total >= 999_500_000 {
        format_scaled_tokens(total as f64 / 1_000_000_000.0, "B", true)
    } else if total >= 999_500 {
        format_scaled_tokens(total as f64 / 1_000_000.0, "M", true)
    } else if total >= 1_000 {
        format_scaled_tokens(total as f64 / 1_000.0, "k", false)
    } else {
        total.to_string()
    }
}

fn format_cache_hit_pct(cached_tokens: u64, tokens_in: u64) -> Option<String> {
    if cached_tokens == 0 || tokens_in == 0 {
        return None;
    }
    let pct = ((cached_tokens.min(tokens_in) as f64 / tokens_in as f64) * 100.0).clamp(0.0, 100.0);
    if pct >= 99.95 {
        Some("100%".to_owned())
    } else {
        let raw = format!("{pct:.1}");
        let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
        Some(format!("{trimmed}%"))
    }
}

#[allow(clippy::too_many_arguments)]
fn format_turn_meta_tooltip(
    agent_backend: Option<AgentBackend>,
    raw_model_id: &str,
    clean_model_label: &str,
    tokens_in: u64,
    tokens_out: u64,
    cached_tokens: u64,
    cost_usd: f64,
    locale: Locale,
) -> String {
    let mut lines = Vec::new();
    let agent_name = agent_backend.map(AgentBackend::display_name);
    let model_line = if !raw_model_id.is_empty() && raw_model_id != clean_model_label {
        format!("{clean_model_label} ({raw_model_id})")
    } else {
        clean_model_label.to_owned()
    };
    match agent_name {
        Some(agent) => lines.push(format!("{agent} · {model_line}")),
        None => lines.push(model_line),
    }
    let total_tokens = tokens_in.saturating_add(tokens_out);
    if total_tokens > 0 {
        let total_fmt = format_compact_tokens(total_tokens);
        let in_fmt = format_compact_tokens(tokens_in);
        let out_fmt = format_compact_tokens(tokens_out);
        let hit_pct = format_cache_hit_pct(cached_tokens, tokens_in);
        let mut usage_line = match locale {
            Locale::ZhCn => {
                if cached_tokens > 0 {
                    let cached_fmt = format_compact_tokens(cached_tokens);
                    match hit_pct {
                        Some(pct) => format!(
                            "{total_fmt} tokens（输入 {in_fmt} · 输出 {out_fmt} · 缓存 {cached_fmt} · 命中率 {pct}）"
                        ),
                        None => format!(
                            "{total_fmt} tokens（输入 {in_fmt} · 输出 {out_fmt} · 缓存 {cached_fmt}）"
                        ),
                    }
                } else {
                    format!("{total_fmt} tokens（输入 {in_fmt} · 输出 {out_fmt}）")
                }
            }
            Locale::EnUs => {
                if cached_tokens > 0 {
                    let cached_fmt = format_compact_tokens(cached_tokens);
                    match hit_pct {
                        Some(pct) => format!(
                            "{total_fmt} tokens ({in_fmt} in · {out_fmt} out · {cached_fmt} cached · {pct} hit)"
                        ),
                        None => format!(
                            "{total_fmt} tokens ({in_fmt} in · {out_fmt} out · {cached_fmt} cached)"
                        ),
                    }
                } else {
                    format!("{total_fmt} tokens ({in_fmt} in · {out_fmt} out)")
                }
            }
        };
        if cost_usd >= 0.0001 {
            usage_line.push_str(&format!(" · ${cost_usd:.4}"));
        }
        lines.push(usage_line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod turn_meta_tests {
    use super::*;

    #[test]
    fn format_compact_tokens_scales_cleanly_across_k_m_b_boundaries() {
        assert_eq!(format_compact_tokens(922), "922");
        assert_eq!(format_compact_tokens(1_000), "1k");
        assert_eq!(format_compact_tokens(11_318), "11.3k");
        assert_eq!(format_compact_tokens(68_864), "68.9k");
        assert_eq!(format_compact_tokens(200_000), "200k");
        assert_eq!(format_compact_tokens(999_500), "1M");
        assert_eq!(format_compact_tokens(1_290_752), "1.29M");
        assert_eq!(format_compact_tokens(1_363_808), "1.36M");
        assert_eq!(format_compact_tokens(1_375_126), "1.38M");
        assert_eq!(format_compact_tokens(12_450_000), "12.4M");
        assert_eq!(format_compact_tokens(1_250_000_000), "1.25B");
    }

    #[test]
    fn format_turn_meta_tooltip_renders_hit_rate_and_compact_units() {
        let zh = format_turn_meta_tooltip(
            Some(AgentBackend::AcpCodeBuddy),
            "deepseek-v4.1-flash",
            "deepseek-v4.1-flash",
            1_363_808,
            11_318,
            1_290_752,
            0.0,
            Locale::ZhCn,
        );
        assert_eq!(
            zh,
            "CodeBuddy · deepseek-v4.1-flash\n1.38M tokens（输入 1.36M · 输出 11.3k · 缓存 1.29M · 命中率 94.6%）"
        );

        let en = format_turn_meta_tooltip(
            Some(AgentBackend::AcpCodeBuddy),
            "deepseek-v4.1-flash",
            "deepseek-v4.1-flash",
            1_363_808,
            11_318,
            1_290_752,
            0.0245,
            Locale::EnUs,
        );
        assert_eq!(
            en,
            "CodeBuddy · deepseek-v4.1-flash\n1.38M tokens (1.36M in · 11.3k out · 1.29M cached · 94.6% hit) · $0.0245"
        );

        let no_cache = format_turn_meta_tooltip(
            None,
            "glm-5.4",
            "GLM-5.4",
            10_200,
            2_300,
            0,
            0.0,
            Locale::ZhCn,
        );
        assert_eq!(
            no_cache,
            "GLM-5.4 (glm-5.4)\n12.5k tokens（输入 10.2k · 输出 2.3k）"
        );
    }
}

