//! Native GPUI Feedback Modal supporting category selection, multiline description,
//! up to 10 screenshots / local file attachments (via `+` menu: Capture Screenshot or
//! Choose Local File), click-to-zoom lightbox previews, and local mock submission.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{InputEvent, Paste, Textarea, TextareaState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClickEvent, ClipboardEntry, ElementId, Entity, ExternalPaths,
    Focusable as _, FontWeight, ImageFormat, InteractiveElement as _, IntoElement, MouseButton,
    ObjectFit, ParentElement as _, PathPromptOptions, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Window, div, img, px,
};

use crate::domain::{ContextChip, ContextChipKind, ToastLevel};
use crate::i18n::{Locale, tr};
use crate::state::{
    AppState, FEEDBACK_MAX_ATTACHMENTS, FeedbackAttachment, FeedbackCategory,
};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_textarea_edit_context_menu;
use crate::ui::controls::{
    ControlSize, ControlTone, FLOATING_BUBBLE_PADDING, action_button, bubble_menu_row, icon_button,
    inline_label, style_floating_bubble,
};
use crate::ui::motion;

struct FeedbackEditorState {
    input: Entity<TextareaState>,
    synced_generation: u64,
    _sub: Subscription,
}

fn category_icon(cat: FeedbackCategory) -> LucideIcon {
    match cat {
        FeedbackCategory::Bug => LucideIcon::Bug,
        FeedbackCategory::Feature => LucideIcon::Sparkles,
        FeedbackCategory::UxPolish => LucideIcon::SlidersHorizontal,
        FeedbackCategory::Other => LucideIcon::MessageCircle,
    }
}

fn format_bytes_short(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn image_format_ext(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Webp => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Svg => "svg",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Ico => "ico",
        ImageFormat::Pnm => "pnm",
    }
}

fn try_paste_feedback_clipboard_media(app_state: &Entity<AppState>, cx: &mut App) -> bool {
    let Some(item) = cx.read_from_clipboard() else {
        return false;
    };
    let mut images: Vec<(Vec<u8>, &'static str)> = Vec::new();
    let mut paths = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                images.push((image.bytes.clone(), image_format_ext(image.format)));
            }
            ClipboardEntry::ExternalPaths(ext_paths) => {
                paths.extend(ext_paths.paths().iter().cloned());
            }
            _ => {}
        }
    }
    if images.is_empty() && paths.is_empty() {
        return false;
    }
    app_state.update(cx, |s, cx| {
        for (bytes, ext) in images {
            if let Err(err) = s.store.attach_feedback_clipboard_image(&bytes, ext) {
                s.store.feedback_modal.error = Some(err);
            }
        }
        if !paths.is_empty() {
            let _ = s.store.attach_feedback_dropped_paths(&paths);
        }
        cx.notify();
    });
    true
}

fn spawn_feedback_file_picker(app_state: Entity<AppState>, locale: Locale, cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(
            tr(
                locale,
                "Choose screenshots or files (up to 10)",
                "选择截图或本地文件（最多 10 张）",
            )
            .into(),
        ),
    });
    let weak = app_state.downgrade();
    cx.spawn(async move |cx| match rx.await {
        Ok(Ok(Some(paths))) => {
            let _ = weak.update(cx, |s, cx| {
                s.store.feedback_modal.add_menu_open = false;
                let (added, skipped) = s.store.add_feedback_attachments(&paths, false);
                if added > 0 && skipped == 0 {
                    let loc = s.store.active_locale();
                    s.store.push_toast(
                        ToastLevel::Info,
                        match loc {
                            Locale::EnUs => format!("Added {added} attachment(s)"),
                            Locale::ZhCn => format!("已添加 {added} 个附件"),
                        },
                        None,
                    );
                }
                cx.notify();
            });
        }
        Ok(Err(err)) => {
            let _ = weak.update(cx, |s, cx| {
                let loc = s.store.active_locale();
                s.store.feedback_modal.add_menu_open = false;
                s.store.push_toast(
                    ToastLevel::Error,
                    tr(loc, "File picker unavailable", "文件选择器不可用"),
                    Some(err.to_string()),
                );
                cx.notify();
            });
        }
        _ => {}
    })
    .detach();
}

fn render_attachment_tile(
    app_state: &Entity<AppState>,
    att: &FeedbackAttachment,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_preview = app_state.clone();
    let st_remove = app_state.clone();
    let att_id = att.id.clone();
    let att_id_rm = att.id.clone();
    let att_path = att.path.clone();
    let att_label = att.label.clone();
    let size_hint = format_bytes_short(att.size_bytes);
    let tip = if size_hint.is_empty() {
        att.label.clone()
    } else {
        format!("{} · {size_hint}", att.label)
    };
    let remove_tip = tr(locale, "Remove attachment", "移除附件");
    let fb_bg = palette.bg_surface_elevated;
    let fb_fg = palette.text_muted;
    let fb_sz = palette.icon(20.0);

    div()
        .id(ElementId::Name(format!("fb-att-tile-{}", att.id).into()))
        .relative()
        .size(px(76.0))
        .flex_shrink_0()
        .rounded_xl()
        .overflow_hidden()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border_subtle)
        .hover(|s| s.border_color(palette.accent))
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            let path_str = att_path.to_string_lossy().into_owned();
            let chip = ContextChip {
                id: att_id.clone(),
                kind: ContextChipKind::File,
                label: att_label.clone(),
                detail: path_str,
            };
            st_preview.update(cx, |s, cx| {
                s.store.feedback_modal.add_menu_open = false;
                s.store.open_attachment_preview(chip, None);
                cx.notify();
            });
        })
        .child(if att.is_image {
            img(att.path.clone())
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || {
                    div()
                        .size_full()
                        .bg(fb_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(LucideIcon::FileImage).size(fb_sz).text_color(fb_fg))
                        .into_any_element()
                })
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .px_1p5()
                .py_1p5()
                .items_center()
                .justify_center()
                .gap_1()
                .child(
                    Icon::new(LucideIcon::FileText)
                        .size(palette.icon(18.0))
                        .text_color(palette.text_secondary),
                )
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .truncate()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_secondary)
                        .child(att.label.clone()),
                )
                .into_any_element()
        })
        .when(att.from_screenshot, |tile| {
            tile.child(
                div()
                    .absolute()
                    .left(px(4.0))
                    .bottom(px(4.0))
                    .px_1()
                    .py(px(1.0))
                    .rounded_sm()
                    .bg(palette.bg_canvas.opacity(0.86))
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_primary)
                    .child(tr(locale, "Shot", "截图")),
            )
        })
        .child(
            div()
                .id(ElementId::Name(format!("fb-att-remove-{}", att.id).into()))
                .absolute()
                .top(px(4.0))
                .right(px(4.0))
                .size(px(18.0))
                .rounded_full()
                .bg(palette.bg_canvas.opacity(0.9))
                .border_1()
                .border_color(palette.border_subtle)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(palette.danger_soft).border_color(palette.danger))
                .tooltip(move |window, cx| Tooltip::new(remove_tip).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let id = att_id_rm.clone();
                    st_remove.update(cx, |s, cx| {
                        s.store.remove_feedback_attachment(&id);
                        cx.notify();
                    });
                })
                .child(
                    Icon::new(LucideIcon::X)
                        .size(palette.icon(10.0))
                        .text_color(palette.text_primary),
                )
                .test_support(),
        )
        .test_support()
}

/// Renders the native GPUI Feedback Modal when `store.feedback_modal.open` is `true`.
pub fn render_feedback_modal(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let (locale, modal) = {
        let store = &app_state.read(cx).store;
        (store.active_locale(), store.feedback_modal.clone())
    };

    // Hide the modal overlay briefly while capturing a real desktop screenshot so the
    // capture shows the app workspace underneath instead of the Feedback dialog itself.
    if modal.capturing_screenshot {
        return div().id("feedback-modal-capturing").into_any_element();
    }

    let app_for_sub = app_state.clone();
    let editor_state = window.use_keyed_state("feedback-modal-editor", cx, move |window, cx| {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 8)
                .placeholder(tr(
                    locale,
                    "Describe the issue, reproduction steps, or feature suggestion…",
                    "请描述你遇到的问题、复现步骤或功能建议…",
                ))
        });
        let st_ev = app_for_sub.clone();
        let sub = cx.subscribe_in(&input, window, move |_, inp, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let val = inp.read(cx).value().to_string();
                st_ev.update(cx, |s, cx| {
                    s.store.feedback_modal.draft_text = val;
                    if s.store.feedback_modal.error.is_some() {
                        s.store.feedback_modal.error = None;
                    }
                    cx.notify();
                });
            }
        });
        FeedbackEditorState {
            input,
            synced_generation: 0,
            _sub: sub,
        }
    });

    let (desc_input, needs_sync) = {
        let r = editor_state.read(cx);
        (r.input.clone(), r.synced_generation != modal.generation)
    };
    if needs_sync {
        desc_input.update(cx, |inp, cx| {
            inp.set_placeholder(
                tr(
                    locale,
                    "Describe the issue, reproduction steps, or feature suggestion…",
                    "请描述你遇到的问题、复现步骤或功能建议…",
                ),
                window,
                cx,
            );
            inp.set_value(modal.draft_text.clone(), window, cx);
            inp.focus_handle(cx).focus(window, cx);
        });
        editor_state.update(cx, |st, _| st.synced_generation = modal.generation);
    }

    let desc_focused = desc_input.read(cx).focus_handle(cx).is_focused(window);
    let current_desc = desc_input.read(cx).value().to_string();
    let att_count = modal.attachments.len();
    let at_limit = att_count >= FEEDBACK_MAX_ATTACHMENTS;
    let can_submit = !current_desc.trim().is_empty() || att_count > 0;

    let st_backdrop = app_state.clone();
    let st_backdrop_drop = app_state.clone();
    let st_card_click = app_state.clone();
    let st_card_drop = app_state.clone();
    let st_card_paste = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_submit = app_state.clone();
    let st_add_toggle = app_state.clone();
    let st_capture = app_state.clone();
    let st_file = app_state.clone();
    let st_diag = app_state.clone();
    let desc_for_submit = desc_input.clone();
    let drop_accent = palette.accent;
    let drop_accent_soft = palette.accent_soft;

    let count_label = format!("{att_count} / {FEEDBACK_MAX_ATTACHMENTS}");

    let card = style_floating_bubble(
        v_flex()
            .id("feedback-modal-card")
            .relative()
            .w(px(548.0))
            .max_w(px(600.0))
            .p_5()
            .gap_4()
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_2().border_color(drop_accent)
            })
            .on_drop(move |paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                let dropped = paths.paths().to_vec();
                if dropped.is_empty() {
                    return;
                }
                st_card_drop.update(cx, |s, cx| {
                    let _ = s.store.attach_feedback_dropped_paths(&dropped);
                    cx.notify();
                });
            })
            .capture_action(move |_: &Paste, _, cx| {
                if try_paste_feedback_clipboard_media(&st_card_paste, cx) {
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                st_card_click.update(cx, |s, cx| {
                    if s.store.feedback_modal.add_menu_open {
                        s.store.feedback_modal.add_menu_open = false;
                        cx.notify();
                    }
                });
            }),
        palette,
    )
    .rounded_2xl()
    // 1. Header
    .child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::MessageSquare)
                            .size(palette.icon(17.0))
                            .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.lg)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "Send Feedback", "问题与建议反馈")),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(palette.accent_soft)
                            .text_size(palette.fonts.micro)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .child("Mock"),
                    ),
            )
            .child(
                icon_button(
                    "feedback-modal-close",
                    LucideIcon::X,
                    ControlSize::Compact,
                    palette,
                )
                .accessibility_label(tr(locale, "Close feedback dialog", "关闭反馈弹窗"))
                .on_click(move |_: &ClickEvent, _, cx| {
                    st_close.update(cx, |s, cx| {
                        s.store.close_feedback_modal();
                        cx.notify();
                    });
                }),
            ),
    )
    // 2. Category selector pills
    .child(
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .children(FeedbackCategory::ALL.into_iter().map(|cat| {
                let selected = modal.category == cat;
                let st_cat = app_state.clone();
                h_flex()
                    .id(ElementId::Name(format!("fb-cat-{}", cat.id_slug()).into()))
                    .cursor_pointer()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded_lg()
                    .bg(if selected {
                        palette.bg_row_active
                    } else {
                        palette.bg_surface_elevated
                    })
                    .border_1()
                    .border_color(if selected {
                        palette.accent.opacity(0.55)
                    } else {
                        palette.border_subtle
                    })
                    .hover(|s| {
                        s.border_color(if selected {
                            palette.accent
                        } else {
                            palette.border
                        })
                    })
                    .on_click(move |_, _, cx| {
                        st_cat.update(cx, |s, cx| {
                            s.store.feedback_modal.category = cat;
                            cx.notify();
                        });
                    })
                    .child(
                        Icon::new(category_icon(cat))
                            .size(palette.icon(13.0))
                            .text_color(if selected {
                                palette.accent
                            } else {
                                palette.text_muted
                            }),
                    )
                    .child(
                        inline_label(cat.label(locale), palette.fonts.xs, palette)
                            .font_weight(if selected {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if selected {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            }),
                    )
                    .test_support()
            })),
    )
    // 3. Feedback message textarea
    .child(
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .child(tr(locale, "Details", "反馈内容")),
            )
            .child(
                div()
                    .id("fb-desc-wrap")
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded_xl()
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(if desc_focused {
                        palette.border_focus
                    } else {
                        palette.border_subtle
                    })
                    .child(with_textarea_edit_context_menu(
                        Textarea::new(&desc_input)
                            .appearance(false)
                            .bordered(false),
                        &desc_input,
                        app_state,
                    ))
                    .test_support(),
            ),
    )
    // 4. Screenshots & Attachments (up to 10) with `+` picker popover
    .child(
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(tr(locale, "Screenshots & Files", "附件截图")),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "(drag & drop, paste image, or click +)",
                                        "（支持拖拽图片、粘贴截图或点击 + 添加）",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("fb-att-count")
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if at_limit {
                                palette.warning
                            } else {
                                palette.text_muted
                            })
                            .child(count_label)
                            .test_support(),
                    ),
            )
            .child(
                h_flex()
                    .id("fb-att-grid")
                    .w_full()
                    .p_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style
                            .border_1()
                            .border_color(drop_accent)
                            .bg(drop_accent_soft)
                    })
                    .flex_wrap()
                    .items_start()
                    .gap_2()
                    .children(
                        modal
                            .attachments
                            .iter()
                            .map(|att| render_attachment_tile(app_state, att, palette, locale)),
                    )
                    .when(!at_limit, |grid| {
                        let add_tip = tr(
                            locale,
                            "Add screenshot or local file (max 10)",
                            "添加屏幕截图或本地文件（最多 10 张）",
                        );
                        grid.child(
                            div()
                                .relative()
                                .child(
                                    v_flex()
                                        .id("fb-add-btn")
                                        .size(px(76.0))
                                        .flex_shrink_0()
                                        .cursor_pointer()
                                        .items_center()
                                        .justify_center()
                                        .gap_1()
                                        .rounded_xl()
                                        .bg(if modal.add_menu_open {
                                            palette.bg_row_active
                                        } else {
                                            palette.bg_surface_elevated
                                        })
                                        .border_1()
                                        .border_color(if modal.add_menu_open {
                                            palette.accent
                                        } else {
                                            palette.border
                                        })
                                        .hover(|s| {
                                            s.bg(palette.bg_row_hover)
                                                .border_color(palette.accent)
                                        })
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(add_tip).build(window, cx)
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            st_add_toggle.update(cx, |s, cx| {
                                                s.store.feedback_modal.add_menu_open =
                                                    !s.store.feedback_modal.add_menu_open;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            Icon::new(LucideIcon::Plus)
                                                .size(palette.icon(18.0))
                                                .text_color(if modal.add_menu_open {
                                                    palette.accent
                                                } else {
                                                    palette.text_secondary
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(tr(locale, "Add", "添加")),
                                        )
                                        .test_support(),
                                )
                                .when(modal.add_menu_open, |anchor| {
                                    let align_right = (att_count % 5) >= 3;
                                    anchor.child(
                                        style_floating_bubble(
                                            v_flex()
                                                .id("fb-add-menu")
                                                .w(px(228.0))
                                                .p(px(FLOATING_BUBBLE_PADDING))
                                                .gap_0p5()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                }),
                                            palette,
                                        )
                                        .absolute()
                                        .when(align_right, gpui_kit::Styled::right_0)
                                        .when(!align_right, gpui_kit::Styled::left_0)
                                        .bottom(px(84.0))
                                        .child(bubble_menu_row(
                                            "fb-add-capture",
                                            Some(
                                                Icon::new(LucideIcon::Image)
                                                    .size(palette.icon(14.0))
                                                    .text_color(palette.accent)
                                                    .into_any_element(),
                                            ),
                                            tr(locale, "Capture Screenshot", "截取当前屏幕"),
                                            Some(tr(locale, "Snap", "截屏").into()),
                                            None,
                                            false,
                                            None,
                                            palette,
                                            move |_, cx| {
                                                st_capture.update(cx, |s, cx| {
                                                    s.capture_feedback_screenshot(cx);
                                                });
                                            },
                                        ))
                                        .child(bubble_menu_row(
                                            "fb-add-file",
                                            Some(
                                                Icon::new(LucideIcon::FolderOpen)
                                                    .size(palette.icon(14.0))
                                                    .text_color(palette.text_secondary)
                                                    .into_any_element(),
                                            ),
                                            tr(locale, "Choose Local File…", "选择本地文件…"),
                                            None,
                                            None,
                                            false,
                                            None,
                                            palette,
                                            move |_, cx| {
                                                let st = st_file.clone();
                                                st.update(cx, |s, cx| {
                                                    s.store.feedback_modal.add_menu_open = false;
                                                    cx.notify();
                                                });
                                                spawn_feedback_file_picker(st, locale, cx);
                                            },
                                        ))
                                        .test_support(),
                                    )
                                }),
                        )
                    })
                    .test_support(),
            ),
    )
    // 5. Diagnostics toggle
    .child(
        h_flex()
            .id("fb-diag-toggle")
            .cursor_pointer()
            .items_center()
            .gap_2()
            .py_0p5()
            .on_click(move |_, _, cx| {
                st_diag.update(cx, |s, cx| {
                    s.store.feedback_modal.include_diagnostics =
                        !s.store.feedback_modal.include_diagnostics;
                    cx.notify();
                });
            })
            .child(
                div()
                    .size(px(15.0))
                    .rounded_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(if modal.include_diagnostics {
                        palette.accent
                    } else {
                        palette.border
                    })
                    .bg(if modal.include_diagnostics {
                        palette.accent
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .when(modal.include_diagnostics, |box_el| {
                        box_el.child(
                            Icon::new(LucideIcon::Check)
                                .size(palette.icon(10.5))
                                .text_color(palette.on_accent),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_secondary)
                    .child(tr(
                        locale,
                        "Include basic diagnostics (app version, OS, theme)",
                        "附带基础诊断信息（应用版本、系统、主题）",
                    )),
            )
            .test_support(),
    )
    // Optional validation error banner
    .when_some(modal.error.clone(), |this, err| {
        this.child(
            div()
                .id("fb-error-banner")
                .w_full()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(palette.danger_soft)
                .border_1()
                .border_color(palette.danger.opacity(0.35))
                .text_size(palette.fonts.xs)
                .text_color(palette.danger)
                .child(err)
                .test_support(),
        )
    })
    // 6. Footer
    .child(
        h_flex()
            .w_full()
            .pt_1()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(tr(
                        locale,
                        "Local mock only · not uploaded to server",
                        "当前为本地 Mock · 暂不上传服务端",
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        action_button(
                            "fb-cancel",
                            tr(locale, "Cancel", "取消"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.store.close_feedback_modal();
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            "fb-submit",
                            tr(locale, "Submit Feedback", "提交反馈"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Send))
                        .disabled(!can_submit)
                        .on_click(move |_, _, cx| {
                            let text = desc_for_submit.read(cx).value().to_string();
                            st_submit.update(cx, |s, cx| {
                                let _ = s.store.submit_feedback_mock(Some(text));
                                cx.notify();
                            });
                        }),
                    ),
            ),
    )
    .test_support();

    div()
        .id("feedback-modal-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.modal_scrim())
        .on_drop(move |paths: &ExternalPaths, _, cx| {
            cx.stop_propagation();
            let dropped = paths.paths().to_vec();
            if dropped.is_empty() {
                return;
            }
            st_backdrop_drop.update(cx, |s, cx| {
                let _ = s.store.attach_feedback_dropped_paths(&dropped);
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.close_feedback_modal();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(card, "anim-feedback-modal"))
        .test_support()
        .into_any_element()
}
