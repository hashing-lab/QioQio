use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Entity, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window,
    div, img, px, rgba,
};

use crate::domain::ToastLevel;
use crate::i18n::{Locale, tr};
use crate::state::{AppState, AttachmentPreviewTarget};
use crate::theme::DesktopPalette;
use crate::ui::composer::attachments::{
    AttachmentPreviewData, attachment_icon_for_path, format_file_size,
    load_attachment_preview_data,
};
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::messages_timeline::render_selectable_code_body;
use crate::ui::motion;

/// Computes bounded `(width, height)` in pixels for the image lightbox so images of any aspect
/// ratio (including ultra-tall screenshots or ultra-wide panoramas) enlarge cleanly within the
/// viewport without ever overflowing.
pub(crate) fn compute_lightbox_image_size(
    viewport_w: f32,
    viewport_h: f32,
    dimensions: Option<(u32, u32)>,
) -> (f32, f32) {
    let max_w = (viewport_w - 112.0).clamp(240.0, 1160.0);
    let max_h = (viewport_h - 96.0).clamp(220.0, 820.0);
    let Some((iw, ih)) = dimensions.filter(|&(w, h)| w > 0 && h > 0) else {
        return (max_w.min(720.0), max_h.min(540.0));
    };
    let (fw, fh) = (iw as f32, ih as f32);
    let fit_scale = (max_w / fw).min(max_h / fh);
    // Enlarge medium images smoothly to fill available space while avoiding excessive upscaling of tiny icons.
    let scale = fit_scale.min(2.5);
    let mut disp_w = (fw * scale).min(max_w);
    let mut disp_h = (fh * scale).min(max_h);
    // Keep very small images (e.g. tiny icons or 1x1 test fixtures) cleanly clickable & visible.
    if disp_w < 96.0 && disp_h < 96.0 {
        let min_scale = (96.0 / fw.max(fh)).min(fit_scale);
        disp_w = (fw * min_scale).min(max_w).max(48.0);
        disp_h = (fh * min_scale).min(max_h).max(48.0);
    }
    (disp_w.max(1.0), disp_h.max(1.0))
}

/// Fullscreen preview overlay:
/// - **Images**: minimal pure lightbox — only the enlarged image (all attributes shown on hover)
///   and a floating close button (`×`), plus click-backdrop / `Esc` to close.
/// - **Code / Text / Folder / Binary**: clean scrollable modal card.
pub fn render_attachment_preview_modal(
    app_state: &Entity<AppState>,
    target: &AttachmentPreviewTarget,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let project_root = store.active_project().map(|p| p.root_path.clone());
    let data = load_attachment_preview_data(&target.chip, project_root.as_deref());

    if let AttachmentPreviewData::Image {
        path,
        ext,
        size_bytes,
        dimensions,
    } = data
    {
        return render_pure_image_lightbox(
            app_state,
            &target.chip.label,
            path,
            &ext,
            size_bytes,
            dimensions,
            palette,
            locale,
            window,
        )
        .into_any_element();
    }

    render_file_preview_modal(app_state, target, data, palette, locale).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_pure_image_lightbox(
    app_state: &Entity<AppState>,
    label: &str,
    path: std::path::PathBuf,
    ext: &str,
    size_bytes: u64,
    dimensions: Option<(u32, u32)>,
    palette: &DesktopPalette,
    locale: Locale,
    window: &Window,
) -> impl IntoElement {
    let vp = window.viewport_size();
    let (disp_w, disp_h) = compute_lightbox_image_size(
        f32::from(vp.width),
        f32::from(vp.height),
        dimensions,
    );
    let ratio = (disp_w / disp_h).max(0.05);

    let mut meta_parts = Vec::new();
    if !ext.is_empty() {
        meta_parts.push(ext.to_ascii_uppercase());
    }
    if let Some((w, h)) = dimensions {
        meta_parts.push(format!("{w}×{h}"));
    }
    meta_parts.push(format_file_size(size_bytes));
    let hover_tip = format!("{label}\n{}\n{}", meta_parts.join(" · "), path.display());

    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let fb_bg = palette.bg_surface_elevated;
    let fb_fg = palette.text_muted;
    let fb_sz = palette.icon(32.0);
    let fb_label = tr(locale, "Unable to render image", "无法渲染该图片");

    div()
        .id("att-preview-backdrop")
        .absolute()
        .inset_0()
        .bg(palette.lightbox_scrim())
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, _, cx| {
            st_bg.update(cx, |s, cx| {
                s.store.close_attachment_preview();
                cx.notify();
            });
        })
        // Floating minimal close button in top-right corner
        .child(
            div()
                .id("att-preview-close")
                .absolute()
                .top_5()
                .right_5()
                .size(px(36.0))
                .rounded_full()
                .bg(rgba(0x181a20cc))
                .border_1()
                .border_color(rgba(0xffffff33))
                .hover(|s| s.bg(rgba(0x181a20f2)))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    st_close.update(cx, |s, cx| {
                        s.store.close_attachment_preview();
                        cx.notify();
                    });
                    cx.stop_propagation();
                })
                .child(
                    Icon::new(LucideIcon::X)
                        .size(px(16.0))
                        .text_color(rgba(0xffffffff)),
                )
                .test_support(),
        )
        // Pure enlarged image — hover reveals all file attributes (name, dimensions, size, path)
        .child(motion::animate_modal_card(
            div()
                .id("att-preview-modal")
                .w(px(disp_w))
                .h(px(disp_h))
                .overflow_hidden()
                .rounded_xl()
                .shadow_lg()
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .tooltip(move |window, cx| Tooltip::new(hover_tip.clone()).build(window, cx))
                .child(
                    div()
                        .id("att-preview-image")
                        .size_full()
                        .overflow_hidden()
                        .rounded_xl()
                        .child(
                            img(path)
                                .w(px(disp_w))
                                .h(px(disp_h))
                                .aspect_ratio(ratio)
                                .rounded_xl()
                                .object_fit(ObjectFit::Contain)
                                .with_fallback(move || {
                                    v_flex()
                                        .size_full()
                                        .rounded_xl()
                                        .bg(fb_bg)
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::FileImage)
                                                .size(fb_sz)
                                                .text_color(fb_fg),
                                        )
                                        .child(div().text_color(fb_fg).child(fb_label))
                                        .into_any_element()
                                }),
                        )
                        .test_support(),
                )
                .test_support(),
            "anim-att-preview",
        ))
}

fn render_file_preview_modal(
    app_state: &Entity<AppState>,
    target: &AttachmentPreviewTarget,
    data: AttachmentPreviewData,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let (resolved_path_opt, meta_badge, copy_text_opt, display_path) = match &data {
        AttachmentPreviewData::Text {
            path,
            ext,
            content,
            line_count,
            size_bytes,
            ..
        } => {
            let mut parts = Vec::new();
            if !ext.is_empty() {
                parts.push(ext.to_ascii_uppercase());
            }
            parts.push(match locale {
                Locale::ZhCn => format!("{line_count} 行"),
                Locale::EnUs => format!("{line_count} lines"),
            });
            parts.push(format_file_size(*size_bytes));
            (
                Some(path.as_path()),
                parts.join(" · "),
                Some(content.clone()),
                path.display().to_string(),
            )
        }
        AttachmentPreviewData::Directory {
            path, total_count, ..
        } => {
            let badge = match locale {
                Locale::ZhCn => format!("文件夹 · {total_count} 项"),
                Locale::EnUs => format!("Folder · {total_count} items"),
            };
            (
                Some(path.as_path()),
                badge,
                None,
                path.display().to_string(),
            )
        }
        AttachmentPreviewData::Binary {
            path,
            ext,
            size_bytes,
        } => {
            let badge = if ext.is_empty() {
                format_file_size(*size_bytes)
            } else {
                format!(
                    "{} · {}",
                    ext.to_ascii_uppercase(),
                    format_file_size(*size_bytes)
                )
            };
            (
                Some(path.as_path()),
                badge,
                None,
                path.display().to_string(),
            )
        }
        AttachmentPreviewData::Missing { display_path } => (
            None,
            tr(locale, "File unavailable", "文件不可访问").to_string(),
            None,
            display_path.clone(),
        ),
        AttachmentPreviewData::Image { .. } => unreachable!("handled by render_pure_image_lightbox"),
    };

    let header_icon = attachment_icon_for_path(resolved_path_opt, &target.chip);
    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let st_copy_path = app_state.clone();
    let st_copy_content = app_state.clone();
    let st_remove = app_state.clone();
    let removable_id = target.removable_composer_chip_id.clone();
    let copy_path_val = display_path.clone();

    let body: AnyElement = match data {
        AttachmentPreviewData::Text {
            ext,
            content,
            truncated,
            ..
        } => v_flex()
            .id("att-preview-code")
            .w_full()
            .h(px(440.0))
            .bg(palette.code_theme.bg)
            .child(
                v_flex()
                    .id("att-preview-code-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_3()
                    .overflow_y_scrollbar()
                    .child(render_selectable_code_body(
                        "att-preview",
                        &ext,
                        &content,
                        palette,
                    )),
            )
            .when(truncated, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(
                            locale,
                            "Preview truncated to first 64 KB / 400 lines",
                            "仅预览前 64 KB / 400 行内容",
                        )),
                )
            })
            .test_support()
            .into_any_element(),
        AttachmentPreviewData::Directory {
            entries,
            total_count,
            ..
        } => v_flex()
            .id("att-preview-dir")
            .w_full()
            .h(px(360.0))
            .bg(palette.bg_surface)
            .child(
                v_flex()
                    .id("att-preview-dir-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_3()
                    .overflow_y_scrollbar()
                    .gap_1()
                    .children(entries.into_iter().map(|(name, is_dir)| {
                        h_flex()
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .rounded_md()
                            .bg(palette.bg_surface_elevated)
                            .child(
                                Icon::new(if is_dir {
                                    LucideIcon::Folder
                                } else {
                                    LucideIcon::FileText
                                })
                                .size(palette.icon(13.5))
                                .text_color(if is_dir {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(name),
                            )
                    }))
                    .when(total_count > 50, |this| {
                        this.child(
                            div()
                                .pt_1()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(match locale {
                                    Locale::ZhCn => format!("其余 {} 项未展开", total_count - 50),
                                    Locale::EnUs => format!("+ {} more entries", total_count - 50),
                                }),
                        )
                    }),
            )
            .test_support()
            .into_any_element(),
        AttachmentPreviewData::Binary {
            ext, size_bytes, ..
        } => v_flex()
            .id("att-preview-binary")
            .w_full()
            .h(px(260.0))
            .p_6()
            .bg(palette.bg_surface)
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .size(px(48.0))
                    .rounded_xl()
                    .bg(palette.accent_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(header_icon)
                            .size(palette.icon(24.0))
                            .text_color(palette.accent),
                    ),
            )
            .child(
                div()
                    .text_size(palette.fonts.body)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(tr(
                        locale,
                        "Binary file — inline text preview unavailable",
                        "二进制文件，暂不支持内联文本预览",
                    )),
            )
            .child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(if ext.is_empty() {
                        format_file_size(size_bytes)
                    } else {
                        format!(
                            "{} · {}",
                            ext.to_ascii_uppercase(),
                            format_file_size(size_bytes)
                        )
                    }),
            )
            .test_support()
            .into_any_element(),
        AttachmentPreviewData::Missing { .. } => v_flex()
            .id("att-preview-missing")
            .w_full()
            .h(px(220.0))
            .p_6()
            .bg(palette.bg_surface)
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(LucideIcon::FileText)
                    .size(palette.icon(28.0))
                    .text_color(palette.text_muted),
            )
            .child(
                div()
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_secondary)
                    .child(tr(
                        locale,
                        "Local file was not found at this path.",
                        "在本地未找到该路径对应的文件。",
                    )),
            )
            .test_support()
            .into_any_element(),
        AttachmentPreviewData::Image { .. } => unreachable!("handled by render_pure_image_lightbox"),
    };

    div()
        .id("att-preview-backdrop")
        .absolute()
        .inset_0()
        .bg(palette.modal_scrim())
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(move |_, _, cx| {
            st_bg.update(cx, |s, cx| {
                s.store.close_attachment_preview();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            v_flex()
                .id("att-preview-modal")
                .w(px(760.0))
                .max_w_full()
                .max_h(px(620.0))
                .rounded_2xl()
                .bg(palette.bg_surface_elevated)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .overflow_hidden()
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .size(px(28.0))
                                        .flex_shrink_0()
                                        .rounded_lg()
                                        .bg(palette.accent_soft)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(header_icon)
                                                .size(palette.icon(15.0))
                                                .text_color(palette.accent),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(target.chip.label.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(meta_badge),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .when_some(copy_text_opt, |row, content| {
                                    row.child(
                                        action_button(
                                            "att-preview-copy-content",
                                            tr(locale, "Copy content", "复制内容"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::Copy))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                content.clone(),
                                            ));
                                            st_copy_content.update(cx, |s, cx| {
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    tr(
                                                        locale,
                                                        "Copied preview content",
                                                        "已复制预览内容",
                                                    ),
                                                    None,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    action_button(
                                        "att-preview-copy-path",
                                        tr(locale, "Copy path", "复制路径"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Copy))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_path_val.clone(),
                                        ));
                                        st_copy_path.update(cx, |s, cx| {
                                            s.store.push_toast(
                                                ToastLevel::Info,
                                                tr(locale, "Copied file path", "已复制文件路径"),
                                                None,
                                            );
                                            cx.notify();
                                        });
                                    }),
                                )
                                .when_some(removable_id, |row, rm_id| {
                                    row.child(
                                        action_button(
                                            "att-preview-remove",
                                            tr(locale, "Remove", "移除"),
                                            ControlTone::Danger,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .icon(Icon::new(LucideIcon::Trash))
                                        .on_click(move |_, _, cx| {
                                            let id = rm_id.clone();
                                            st_remove.update(cx, |s, cx| {
                                                s.store.remove_composer_chip(&id);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    icon_button(
                                        "att-preview-close",
                                        LucideIcon::X,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_close.update(cx, |s, cx| {
                                            s.store.close_attachment_preview();
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                .child(body)
                .child(
                    h_flex()
                        .px_4()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(display_path),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "Esc to close", "按 Esc 关闭")),
                        ),
                )
                .test_support(),
            "anim-att-preview",
        ))
}

#[cfg(test)]
mod tests {
    use super::compute_lightbox_image_size;

    #[test]
    fn lightbox_image_size_fits_tall_wide_and_tiny_images_within_viewport() {
        // Tall portrait screenshot (350x758) inside 1440x900
        let (w, h) = compute_lightbox_image_size(1440.0, 900.0, Some((350, 758)));
        assert!(h <= 804.0 && w <= 1160.0, "tall image overflowed: {w}x{h}");
        assert!(((w / h) - (350.0 / 758.0)).abs() < 0.02);

        // Ultra-tall image (300x4000) inside 1024x680
        let (w2, h2) = compute_lightbox_image_size(1024.0, 680.0, Some((300, 4000)));
        assert!(h2 <= 584.0 && w2 <= 912.0, "ultra-tall overflowed: {w2}x{h2}");

        // Ultra-wide panorama (4000x600) inside 1024x680
        let (w3, h3) = compute_lightbox_image_size(1024.0, 680.0, Some((4000, 600)));
        assert!(w3 <= 912.0 && h3 <= 584.0, "ultra-wide overflowed: {w3}x{h3}");

        // Tiny 1x1 test image remains visible & bounded
        let (w4, h4) = compute_lightbox_image_size(1360.0, 900.0, Some((1, 1)));
        assert!((48.0..=120.0).contains(&w4) && (48.0..=120.0).contains(&h4));
    }
}
