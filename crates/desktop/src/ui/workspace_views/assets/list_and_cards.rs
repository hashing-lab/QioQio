//! Card grid and compact List dual view for the Asset Space Explorer.

use std::path::PathBuf;

use gpui_kit::component::button::{ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::{ClipboardItem, MouseButton, ObjectFit, StyledImage as _, img};
use qioqio_assets::{AssetKind, AssetRecord, AssetScope, Sensitivity, StorageMode};

use super::super::*;
use super::{kind_icon, kind_label};
use crate::state::{AssetViewMode, DeleteConfirmTarget};
use crate::ui::composer::attachments::{format_file_size, sniff_image_dimensions};
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some(close_br) = (i + 1..chars.len()).find(|&j| chars[j] == ']')
            && close_br + 1 < chars.len()
            && chars[close_br + 1] == '('
            && let Some(close_pa) = (close_br + 2..chars.len()).find(|&j| chars[j] == ')')
        {
            for &c in &chars[i + 1..close_br] {
                out.push(c);
            }
            i = close_pa + 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Converts a Markdown summary into a clean single-paragraph plain-text snippet for cards/rows.
fn plain_text_summary_preview(raw: &str, max_chars: usize) -> String {
    let mut cleaned_lines: Vec<String> = Vec::new();
    for line in raw.lines() {
        let mut s = line.trim();
        if s.is_empty() || s.starts_with("```") {
            continue;
        }
        let without_hashes = s.trim_start_matches('#');
        if without_hashes.len() < s.len() && without_hashes.starts_with(' ') {
            s = without_hashes.trim_start();
        }
        while let Some(rest) = s.strip_prefix("> ") {
            s = rest.trim_start();
        }
        if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
            s = rest.trim_start();
        }
        let unlinked = strip_markdown_links(s);
        let stripped = unlinked
            .replace("**", "")
            .replace("__", "")
            .replace("~~", "")
            .replace('`', "");
        let collapsed: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            cleaned_lines.push(collapsed);
        }
    }
    let joined = cleaned_lines.join(" · ");
    let mut chars = joined.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn is_renderable_image_asset(rec: &AssetRecord, local_path: Option<&PathBuf>) -> bool {
    let is_img = rec.kind == AssetKind::Image
        || rec
            .mime_type
            .as_deref()
            .is_some_and(|m| m.trim().to_ascii_lowercase().starts_with("image/"));
    if !is_img {
        return false;
    }
    let Some(path) = local_path else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() > 32 * 1024 * 1024 {
        return false;
    }
    sniff_image_dimensions(path)
        .is_some_and(|(w, h)| u64::from(w) * u64::from(h) <= 40_000_000)
}

fn render_asset_thumbnail(
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    size_px: f32,
    pal: &DesktopPalette,
) -> AnyElement {
    let icon = kind_icon(rec.kind);
    let fallback_bg = pal.bg_canvas;
    let fallback_fg = pal.accent;
    let icon_sz = pal.icon((size_px * 0.45).max(14.0));

    if is_renderable_image_asset(rec, local_path.as_ref())
        && let Some(path) = local_path
    {
        return div()
            .size(px(size_px))
            .flex_shrink_0()
            .overflow_hidden()
            .rounded_md()
            .bg(fallback_bg)
            .border_1()
            .border_color(pal.border_subtle)
            .child(
                img(path)
                    .size(px(size_px))
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(move || {
                        div()
                            .size(px(size_px))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(icon_sz).text_color(fallback_fg))
                            .into_any_element()
                    }),
            )
            .into_any_element();
    }

    div()
        .size(px(size_px))
        .flex_shrink_0()
        .rounded_md()
        .bg(fallback_bg)
        .border_1()
        .border_color(pal.border_subtle)
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(icon).size(icon_sz).text_color(fallback_fg))
        .into_any_element()
}

fn compact_asset_meta_line(rec: &AssetRecord, locale: Locale) -> String {
    let kind = kind_label(rec.kind, locale);
    let storage = match rec.storage_mode {
        StorageMode::ManagedBlob => tr(locale, "blob", "托管"),
        StorageMode::ExternalRef => tr(locale, "ext", "外链"),
        StorageMode::Inline => tr(locale, "inline", "内联"),
    };
    if rec.size_bytes > 0 {
        format!("{kind} · {storage} · {}", format_file_size(rec.size_bytes))
    } else {
        format!("{kind} · {storage}")
    }
}

fn render_secret_chip(locale: Locale, pal: &DesktopPalette) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .px_1()
        .py(px(1.0))
        .gap_0p5()
        .items_center()
        .rounded_sm()
        .bg(pal.danger_soft)
        .border_1()
        .border_color(pal.danger.opacity(0.32))
        .child(
            Icon::new(LucideIcon::Lock)
                .size(pal.icon(9.5))
                .text_color(pal.danger),
        )
        .child(
            div()
                .font_family(pal.mono_font_family)
                .text_size(pal.fonts.micro)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(pal.danger)
                .child(tr(locale, "SECRET", "机密")),
        )
        .into_any_element()
}

fn build_asset_context_menu(
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    locale: Locale,
) -> ContextMenuBuilder {
    let rec_insert = rec.clone();
    let path_insert = local_path.clone();
    let st_insert = app_state.clone();
    let id_edit = rec.id.clone();
    let st_edit = app_state.clone();

    let mut menu = ContextMenuBuilder::new("asset-item-menu")
        .item(
            "asset-ctx-insert",
            tr(locale, "Reference in chat", "引用到对话"),
            Some(LucideIcon::MessageSquare),
            move |_, cx| {
                let rec = rec_insert.clone();
                let path = path_insert.clone();
                st_insert.update(cx, |s, cx| {
                    s.store.add_composer_asset_chip(&rec, path.as_deref());
                    s.store.close_assets_explorer();
                    let loc = s.store.active_locale();
                    s.store.push_toast(
                        ToastLevel::Success,
                        tr(loc, "Attached asset reference to composer", "已将资产引用添加到输入框"),
                        Some(rec.title),
                    );
                    cx.notify();
                });
            },
        )
        .item(
            "asset-ctx-edit",
            tr(locale, "Edit / Rename…", "编辑 / 重命名…"),
            Some(LucideIcon::Pencil),
            move |_, cx| {
                let id = id_edit.clone();
                st_edit.update(cx, |s, cx| {
                    s.store.start_editing_asset(&id);
                    cx.notify();
                });
            },
        );

    if let Some(path) = local_path {
        let path_copy = path.display().to_string();
        let st_copy = app_state.clone();
        let path_open = path.clone();
        let st_open = app_state.clone();
        let path_reveal = path;
        let st_reveal = app_state.clone();
        menu = menu
            .item(
                "asset-ctx-copy-path",
                tr(locale, "Copy path", "复制路径"),
                Some(LucideIcon::Copy),
                move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path_copy.clone()));
                    st_copy.update(cx, |s, cx| {
                        let loc = s.store.active_locale();
                        s.store.push_toast(
                            ToastLevel::Info,
                            tr(loc, "Copied asset path", "已复制资产路径"),
                            Some(path_copy.clone()),
                        );
                        cx.notify();
                    });
                },
            )
            .item(
                "asset-ctx-open",
                tr(locale, "Open file", "打开文件"),
                Some(LucideIcon::ArrowUpRight),
                move |_, cx| {
                    let p = path_open.clone();
                    st_open.update(cx, |s, cx| {
                        s.store.open_asset_externally(&p);
                        cx.notify();
                    });
                },
            )
            .item(
                "asset-ctx-reveal",
                tr(locale, "Reveal in folder", "在文件夹中显示"),
                Some(LucideIcon::FolderOpen),
                move |_, cx| {
                    let p = path_reveal.clone();
                    st_reveal.update(cx, |s, cx| {
                        s.store.reveal_asset_in_folder(&p);
                        cx.notify();
                    });
                },
            );
    } else if let Some(text) = rec
        .inline_text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!rec.summary.trim().is_empty()).then_some(rec.summary.as_str()))
    {
        let text_copy = text.to_owned();
        let st_copy = app_state.clone();
        menu = menu.item(
            "asset-ctx-copy-content",
            tr(locale, "Copy content", "复制内容"),
            Some(LucideIcon::Copy),
            move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text_copy.clone()));
                st_copy.update(cx, |s, cx| {
                    let loc = s.store.active_locale();
                    s.store.push_toast(
                        ToastLevel::Info,
                        tr(loc, "Copied asset content", "已复制资产内容"),
                        None,
                    );
                    cx.notify();
                });
            },
        );
    }

    let next_scope = match rec.scope {
        AssetScope::Session => Some(AssetScope::Project),
        AssetScope::Project => Some(AssetScope::Global),
        AssetScope::Global => None,
    };
    if let Some(target_scope) = next_scope
        && rec.sensitivity != Sensitivity::Secret
    {
        let source_scope = rec.scope;
        let id_promote = rec.id.clone();
        let st_promote = app_state.clone();
        let label = match target_scope {
            AssetScope::Project => tr(locale, "Promote to project", "提升至项目"),
            AssetScope::Global => tr(locale, "Promote to global", "提升至全局"),
            AssetScope::Session => tr(locale, "Promote", "提升"),
        };
        menu = menu.item(
            "asset-ctx-promote",
            label,
            Some(LucideIcon::ArrowUp),
            move |_, cx| {
                let id = id_promote.clone();
                st_promote.update(cx, |s, cx| {
                    let _ = s.store.promote_asset_by_id(source_scope, &id, target_scope);
                    cx.notify();
                });
            },
        );
    }

    let del_target = DeleteConfirmTarget::for_asset(rec);
    let del_label = if rec.storage_mode == StorageMode::ExternalRef {
        tr(locale, "Remove link", "移除引用")
    } else {
        tr(locale, "Delete asset", "删除资产")
    };
    let st_del = app_state.clone();
    menu.separator().danger_item(
        "asset-ctx-delete",
        del_label,
        Some(LucideIcon::Trash),
        move |_, cx| {
            let target = del_target.clone();
            st_del.update(cx, |s, cx| {
                s.store.delete_confirm_modal = Some(target);
                cx.notify();
            });
        },
    )
}

fn build_assets_batch_context_menu(
    app_state: &Entity<AppState>,
    scope: AssetScope,
    records: &[AssetRecord],
    locale: Locale,
) -> ContextMenuBuilder {
    let count = records.len();
    let ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
    let ids_insert = ids.clone();
    let st_insert = app_state.clone();
    let st_clear = app_state.clone();

    let insert_label = match locale {
        Locale::ZhCn => format!("批量引用到对话 ({count})"),
        Locale::EnUs => format!("Reference {count} assets in chat"),
    };
    let mut menu = ContextMenuBuilder::new("asset-batch-menu").item(
        "asset-ctx-bulk-insert",
        insert_label,
        Some(LucideIcon::MessageSquare),
        move |_, cx| {
            let ids = ids_insert.clone();
            st_insert.update(cx, |s, cx| {
                s.store.insert_assets_into_chat_batch(&ids);
                cx.notify();
            });
        },
    );

    let next_scope = match scope {
        AssetScope::Session => Some(AssetScope::Project),
        AssetScope::Project => Some(AssetScope::Global),
        AssetScope::Global => None,
    };
    let promotable_count = records
        .iter()
        .filter(|r| r.sensitivity != Sensitivity::Secret)
        .count();
    if let Some(target_scope) = next_scope
        && promotable_count > 0
    {
        let ids_promote = ids.clone();
        let st_promote = app_state.clone();
        let promote_label = match (locale, target_scope) {
            (Locale::ZhCn, AssetScope::Project) => format!("批量提升至项目 ({promotable_count})"),
            (Locale::ZhCn, AssetScope::Global) => format!("批量提升至全局 ({promotable_count})"),
            (Locale::EnUs, AssetScope::Project) => {
                format!("Promote {promotable_count} to project")
            }
            (Locale::EnUs, AssetScope::Global) => format!("Promote {promotable_count} to global"),
            _ => tr(locale, "Promote selected", "批量提升").to_owned(),
        };
        menu = menu.item(
            "asset-ctx-bulk-promote",
            promote_label,
            Some(LucideIcon::ArrowUp),
            move |_, cx| {
                let ids = ids_promote.clone();
                st_promote.update(cx, |s, cx| {
                    let _ = s.store.promote_assets_batch(scope, &ids, target_scope);
                    cx.notify();
                });
            },
        );
    }

    menu = menu.item(
        "asset-ctx-bulk-clear",
        tr(locale, "Clear selection", "取消选择"),
        Some(LucideIcon::X),
        move |_, cx| {
            st_clear.update(cx, |s, cx| {
                s.store.clear_asset_multi_selection();
                cx.notify();
            });
        },
    );

    let ids_del = ids;
    let st_del = app_state.clone();
    let all_ext = records
        .iter()
        .all(|r| r.storage_mode == StorageMode::ExternalRef);
    let del_label = match (locale, all_ext) {
        (Locale::ZhCn, true) => format!("批量移除 {count} 项引用"),
        (Locale::ZhCn, false) => format!("批量删除 {count} 项资产"),
        (Locale::EnUs, true) => format!("Remove {count} links"),
        (Locale::EnUs, false) => format!("Delete {count} assets"),
    };
    menu.separator().danger_item(
        "asset-ctx-bulk-delete",
        del_label,
        Some(LucideIcon::Trash),
        move |_, cx| {
            let ids = ids_del.clone();
            st_del.update(cx, |s, cx| {
                if let Some(target) = s.store.build_assets_delete_confirm_target(&ids) {
                    s.store.delete_confirm_modal = Some(target);
                    cx.notify();
                }
            });
        },
    )
}

fn render_asset_select_checkbox(
    app_state: &Entity<AppState>,
    asset_id: &str,
    checked: bool,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let id = asset_id.to_owned();
    let st = app_state.clone();
    div()
        .id(ElementId::Name(format!("asset-check-{asset_id}").into()))
        .size(px(18.0))
        .flex_shrink_0()
        .rounded_sm()
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .bg(if checked { pal.accent } else { pal.bg_canvas })
        .border_1()
        .border_color(if checked {
            pal.accent
        } else {
            pal.text_muted.opacity(0.45)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |event, _, cx| {
            cx.stop_propagation();
            let id = id.clone();
            let shift = event.modifiers().shift;
            st.update(cx, |s, cx| {
                s.store.handle_asset_item_click(&id, true, shift);
                cx.notify();
            });
        })
        .when(checked, |box_el| {
            box_el.child(
                Icon::new(LucideIcon::Check)
                    .size(pal.icon(11.5))
                    .text_color(pal.on_accent),
            )
        })
        .test_support()
        .into_any_element()
}

fn render_asset_quick_actions(
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let id_edit = rec.id.clone();
    let st_edit = app_state.clone();
    let del_target = DeleteConfirmTarget::for_asset(rec);
    let del_tooltip = if rec.storage_mode == StorageMode::ExternalRef {
        tr(locale, "Remove link", "移除引用")
    } else {
        tr(locale, "Delete asset", "删除资产")
    };
    let st_del = app_state.clone();
    let quiet_variant = ButtonCustomVariant::new(cx)
        .foreground(palette.text_muted)
        .hover(palette.action_hover())
        .active(palette.text_primary.opacity(0.18));

    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_0p5()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            icon_button(
                ElementId::Name(format!("asset-edit-{}", rec.id).into()),
                LucideIcon::Pencil,
                ControlSize::Compact,
                palette,
            )
            .custom(quiet_variant)
            .tooltip(tr(locale, "Edit / Rename", "编辑 / 重命名"))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let id = id_edit.clone();
                st_edit.update(cx, |s, cx| {
                    s.store.start_editing_asset(&id);
                    cx.notify();
                });
            }),
        )
        .child(
            icon_button(
                ElementId::Name(format!("asset-delete-{}", rec.id).into()),
                LucideIcon::Trash,
                ControlSize::Compact,
                palette,
            )
            .custom(quiet_variant)
            .tooltip(del_tooltip)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let target = del_target.clone();
                st_del.update(cx, |s, cx| {
                    s.store.delete_confirm_modal = Some(target);
                    cx.notify();
                });
            }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_asset_card(
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    selected: bool,
    show_checkbox: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let id_click = rec.id.clone();
    let st_sel = app_state.clone();
    let st_ctx = app_state.clone();
    let rec_ctx = rec.clone();
    let path_ctx = local_path.clone();
    let summary_disp = plain_text_summary_preview(&rec.summary, 96);
    let meta_line = compact_asset_meta_line(rec, locale);
    let has_footer_meta = !summary_disp.trim().is_empty() || !rec.tags.is_empty();
    let tags_inline = if rec.tags.is_empty() {
        String::new()
    } else {
        let mut parts: Vec<String> = rec.tags.iter().take(3).map(|t| format!("#{t}")).collect();
        if rec.tags.len() > 3 {
            parts.push(format!("+{}", rec.tags.len() - 3));
        }
        parts.join(" ")
    };

    v_flex()
        .id(ElementId::Name(format!("asset-card-{}", rec.id).into()))
        .w_full()
        .h_full()
        .min_w_0()
        .px_2p5()
        .py_2()
        .gap_1p5()
        .cursor_pointer()
        .rounded_lg()
        .bg(if selected {
            pal.accent_soft
        } else {
            pal.bg_surface
        })
        .border_1()
        .border_color(if selected {
            pal.accent
        } else {
            pal.border_subtle
        })
        .hover(|s| s.border_color(pal.accent.opacity(0.65)))
        .on_click(move |event, _, cx| {
            let id = id_click.clone();
            let mods = event.modifiers();
            let ctrl_or_cmd = mods.control || mods.platform;
            let shift = mods.shift;
            st_sel.update(cx, |s, cx| {
                s.store.handle_asset_item_click(&id, ctrl_or_cmd, shift);
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            let menu = {
                let store = &st_ctx.read(cx).store;
                if store.is_asset_multi_select_active()
                    && store.assets.selected_asset_ids.contains(&rec_ctx.id)
                {
                    let targets = store.selected_visible_assets();
                    build_assets_batch_context_menu(&st_ctx, store.assets.scope, &targets, locale)
                } else {
                    build_asset_context_menu(&st_ctx, &rec_ctx, path_ctx.clone(), locale)
                }
            };
            open_context_menu(&st_ctx, ev.position, menu, window, cx);
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .when(show_checkbox, |row| {
                    row.child(render_asset_select_checkbox(
                        app_state,
                        &rec.id,
                        selected,
                        palette,
                    ))
                })
                .child(render_asset_thumbnail(rec, local_path, 36.0, &pal))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(pal.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(pal.text_primary)
                                        .truncate()
                                        .child(rec.title.clone()),
                                )
                                .when(rec.sensitivity == Sensitivity::Secret, |row| {
                                    row.child(render_secret_chip(locale, &pal))
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .truncate()
                                .child(meta_line),
                        ),
                )
                .child(render_asset_quick_actions(app_state, rec, locale, palette, cx)),
        )
        .when(has_footer_meta, |col| {
            col.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .when(!summary_disp.trim().is_empty(), |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .truncate()
                                .child(summary_disp),
                        )
                    })
                    .when(!tags_inline.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(140.0))
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .truncate()
                                .child(tags_inline),
                        )
                    }),
            )
        })
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_asset_list_row(
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    selected: bool,
    show_checkbox: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let id_click = rec.id.clone();
    let st_sel = app_state.clone();
    let st_ctx = app_state.clone();
    let rec_ctx = rec.clone();
    let path_ctx = local_path.clone();
    let meta_line = compact_asset_meta_line(rec, locale);

    h_flex()
        .id(ElementId::Name(format!("asset-row-{}", rec.id).into()))
        .w_full()
        .px_2p5()
        .py_1p5()
        .gap_2()
        .items_center()
        .cursor_pointer()
        .rounded_lg()
        .bg(if selected {
            pal.accent_soft
        } else {
            pal.bg_surface
        })
        .border_1()
        .border_color(if selected {
            pal.accent
        } else {
            pal.border_subtle
        })
        .hover(|s| s.border_color(pal.accent.opacity(0.65)))
        .on_click(move |event, _, cx| {
            let id = id_click.clone();
            let mods = event.modifiers();
            let ctrl_or_cmd = mods.control || mods.platform;
            let shift = mods.shift;
            st_sel.update(cx, |s, cx| {
                s.store.handle_asset_item_click(&id, ctrl_or_cmd, shift);
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            let menu = {
                let store = &st_ctx.read(cx).store;
                if store.is_asset_multi_select_active()
                    && store.assets.selected_asset_ids.contains(&rec_ctx.id)
                {
                    let targets = store.selected_visible_assets();
                    build_assets_batch_context_menu(&st_ctx, store.assets.scope, &targets, locale)
                } else {
                    build_asset_context_menu(&st_ctx, &rec_ctx, path_ctx.clone(), locale)
                }
            };
            open_context_menu(&st_ctx, ev.position, menu, window, cx);
        })
        .when(show_checkbox, |row| {
            row.child(render_asset_select_checkbox(
                app_state,
                &rec.id,
                selected,
                palette,
            ))
        })
        .child(render_asset_thumbnail(rec, local_path, 24.0, &pal))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(260.0))
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_primary)
                        .truncate()
                        .child(rec.title.clone()),
                )
                .when(!rec.tags.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(pal.mono_font_family)
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .truncate()
                            .child(
                                rec.tags
                                    .iter()
                                    .map(|t| format!("#{t}"))
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            ),
                    )
                })
                .when(rec.tags.is_empty() && !rec.summary.trim().is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .truncate()
                            .child(plain_text_summary_preview(&rec.summary, 110)),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .when(rec.sensitivity == Sensitivity::Secret, |row| {
                    row.child(render_secret_chip(locale, &pal))
                })
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .whitespace_nowrap()
                        .child(meta_line),
                )
                .child(render_asset_quick_actions(app_state, rec, locale, palette, cx)),
        )
        .test_support()
        .into_any_element()
}

pub(super) fn render_assets_collection(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets_state = &store.assets;
    let scope_root = store.resolved_asset_dir(assets_state.scope);
    let show_checkboxes = !assets_state.selected_asset_ids.is_empty();
    let view_mode = assets_state.view_mode;
    let win_w = f32::from(window.viewport_size().width);
    let sidebar_w = if store.sidebar_open {
        store.config.sidebar_width
    } else {
        0.0
    };
    let drawer_w = if assets_state.selected_detail.is_some() {
        super::detail_drawer::detail_drawer_width(win_w, false)
    } else {
        0.0
    };
    let avail_w = (win_w - sidebar_w - drawer_w - 24.0).max(240.0);
    let card_cols: usize = ((avail_w + 8.0) / 270.0).floor().clamp(1.0, 5.0) as usize;

    if assets_state.items.is_empty() {
        let has_active_filter =
            assets_state.kind_filter.is_some() || !assets_state.search_query.trim().is_empty();
        let st_reset = app_state.clone();
        return v_flex()
            .flex_1()
            .h_full()
            .items_center()
            .justify_center()
            .p_8()
            .child(
                v_flex()
                    .max_w(px(500.0))
                    .p_6()
                    .gap_3()
                    .items_center()
                    .map(|s| crate::ui::controls::style_surface_card(s, &pal))
                    .child(
                        Icon::new(if has_active_filter {
                            LucideIcon::Search
                        } else {
                            LucideIcon::Layers
                        })
                        .size(pal.icon(28.0))
                        .text_color(pal.accent),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(pal.text_primary)
                            .child(if has_active_filter {
                                tr(locale, "No matching assets", "未找到匹配的资产")
                            } else {
                                tr(locale, "No assets in this scope yet", "当前作用域暂无资产")
                            }),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.xs)
                            .text_color(pal.text_muted)
                            .child(if has_active_filter {
                                tr(
                                    locale,
                                    "Try a different search query or reset the active kind/search filters.",
                                    "请调整搜索关键词，或重置当前类型与搜索筛选条件。",
                                )
                            } else {
                                tr(
                                    locale,
                                    "Click 'New' to create an inline asset, import or drag & drop files here, or switch Global / Project / Session scope.",
                                    "点击“新建”创建内联资产、点击“导入文件”或直接拖入本地文件/图片，或切换 全局 / 项目 / 会话 作用域。",
                                )
                            }),
                    )
                    .when(has_active_filter, |col| {
                        col.child(
                            action_button(
                                "assets-empty-reset-filters",
                                tr(locale, "Reset Filters", "重置筛选"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_reset.update(cx, |s, cx| {
                                    s.store.set_assets_kind_filter(None);
                                    s.store.set_assets_search_query("");
                                    s.store.set_assets_graph_state_filter(None);
                                    s.store.set_assets_graph_rel_filter(None);
                                    s.store.assets.search_sync_gen =
                                        s.store.assets.search_sync_gen.wrapping_add(1);
                                    cx.notify();
                                });
                            }),
                        )
                    }),
            )
            .into_any_element();
    }

    let cards_or_rows: AnyElement = match view_mode {
        AssetViewMode::Card => v_flex()
            .id("assets-card-grid")
            .w_full()
            .gap_2()
            .children(assets_state.items.chunks(card_cols).map(|row_items| {
                let pad_slots = card_cols.saturating_sub(row_items.len());
                h_flex()
                    .w_full()
                    .items_stretch()
                    .gap_2()
                    .children(row_items.iter().map(|rec| {
                        let local_path = scope_root
                            .as_deref()
                            .and_then(|root| rec.resolved_local_path(root));
                        div().flex_1().min_w_0().child(render_asset_card(
                            app_state,
                            rec,
                            local_path,
                            store.is_asset_selected(&rec.id),
                            show_checkboxes,
                            locale,
                            palette,
                            cx,
                        ))
                    }))
                    .children((0..pad_slots).map(|_| div().flex_1().min_w_0()))
            }))
            .test_support()
            .into_any_element(),
        AssetViewMode::List | AssetViewMode::Graph => v_flex()
            .id("assets-list-view")
            .w_full()
            .gap_1()
            .children(assets_state.items.iter().map(|rec| {
                let local_path = scope_root
                    .as_deref()
                    .and_then(|root| rec.resolved_local_path(root));
                render_asset_list_row(
                    app_state,
                    rec,
                    local_path,
                    store.is_asset_selected(&rec.id),
                    show_checkboxes,
                    locale,
                    palette,
                    cx,
                )
            }))
            .test_support()
            .into_any_element(),
    };

    div()
        .id("assets-collection-scroll")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scrollbar()
        .p_3()
        .child(cards_or_rows)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::plain_text_summary_preview;

    #[test]
    fn plain_text_summary_strips_inline_markdown_and_keeps_snake_case() {
        assert_eq!(
            plain_text_summary_preview(
                "Native GPUI `ManagedBlob` image preview generated locally.",
                128,
            ),
            "Native GPUI ManagedBlob image preview generated locally."
        );
        assert_eq!(
            plain_text_summary_preview(
                "## Overview\n\nRendered **architecture** with [spec](https://example.com) and `snake_case_id`.",
                128,
            ),
            "Overview · Rendered architecture with spec and snake_case_id."
        );
        assert_eq!(plain_text_summary_preview("abcdef", 4), "abcd…");
    }
}
