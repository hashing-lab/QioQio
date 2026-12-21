//! Card grid and compact List dual view for the Asset Space Explorer.

use std::path::PathBuf;

use gpui_kit::{ObjectFit, StyledImage as _, img};
use qioqio_assets::{AssetKind, AssetRecord, Sensitivity, StorageMode};

use super::super::*;
use super::{badge_pill, kind_icon, kind_label, storage_mode_label};
use crate::state::AssetViewMode;
use crate::ui::composer::attachments::{format_file_size, sniff_image_dimensions};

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

fn render_sensitivity_and_storage_badges(
    rec: &AssetRecord,
    locale: Locale,
    pal: &DesktopPalette,
) -> Vec<AnyElement> {
    let mut badges = Vec::new();
    badges.push(badge_pill(
        kind_label(rec.kind, locale),
        pal.accent,
        pal.accent_soft,
        pal,
    ));
    let storage_tag = match rec.storage_mode {
        StorageMode::ManagedBlob => tr(locale, "blob", "托管"),
        StorageMode::ExternalRef => tr(locale, "ext-ref", "外链"),
        StorageMode::Inline => tr(locale, "inline", "内联"),
    };
    badges.push(badge_pill(
        storage_tag,
        pal.text_secondary,
        pal.bg_canvas,
        pal,
    ));
    if rec.sensitivity == Sensitivity::Secret {
        badges.push(
            h_flex()
                .px_1p5()
                .py_0p5()
                .gap_1()
                .items_center()
                .rounded_sm()
                .bg(pal.danger_soft)
                .border_1()
                .border_color(pal.danger.opacity(0.35))
                .child(
                    Icon::new(LucideIcon::Lock)
                        .size(pal.icon(10.0))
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
                .into_any_element(),
        );
    }
    badges
}

fn render_asset_card(
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    selected: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let id_click = rec.id.clone();
    let st_sel = app_state.clone();
    let summary_preview: String = rec.summary.chars().take(120).collect();
    let summary_disp = if rec.summary.chars().count() > 120 {
        format!("{summary_preview}…")
    } else {
        summary_preview
    };
    let size_text = if rec.size_bytes > 0 {
        format_file_size(rec.size_bytes)
    } else {
        storage_mode_label(rec.storage_mode, locale).to_owned()
    };

    v_flex()
        .id(ElementId::Name(format!("asset-card-{}", rec.id).into()))
        .w(px(268.0))
        .p_3()
        .gap_2()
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
        .hover(|s| s.border_color(pal.accent.opacity(0.75)))
        .on_click(move |_, _, cx| {
            let id = id_click.clone();
            st_sel.update(cx, |s, cx| {
                s.store.select_asset(Some(id));
                cx.notify();
            });
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2p5()
                .child(render_asset_thumbnail(rec, local_path, 40.0, &pal))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .truncate()
                                .child(rec.title.clone()),
                        )
                        .child(
                            div()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .truncate()
                                .child(size_text),
                        ),
                ),
        )
        .when(!summary_disp.trim().is_empty(), |col| {
            col.child(
                div()
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_secondary)
                    .line_height(gpui_kit::relative(1.4))
                    .child(summary_disp),
            )
        })
        .child(
            h_flex()
                .w_full()
                .gap_1()
                .flex_wrap()
                .children(render_sensitivity_and_storage_badges(rec, locale, &pal)),
        )
        .when(!rec.tags.is_empty(), |col| {
            let shown_tags = rec.tags.iter().take(4);
            let extra = rec.tags.len().saturating_sub(4);
            col.child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .flex_wrap()
                    .children(shown_tags.map(|tag| {
                        badge_pill(&format!("#{tag}"), pal.text_muted, pal.bg_canvas, &pal)
                    }))
                    .when(extra > 0, |row| {
                        row.child(badge_pill(
                            &format!("+{extra}"),
                            pal.text_muted,
                            pal.bg_canvas,
                            &pal,
                        ))
                    }),
            )
        })
        .test_support()
        .into_any_element()
}

fn render_asset_list_row(
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    selected: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let id_click = rec.id.clone();
    let st_sel = app_state.clone();
    let size_text = if rec.size_bytes > 0 {
        format_file_size(rec.size_bytes)
    } else {
        "—".to_owned()
    };

    h_flex()
        .id(ElementId::Name(format!("asset-row-{}", rec.id).into()))
        .w_full()
        .px_3()
        .py_2()
        .gap_2p5()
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
        .hover(|s| s.border_color(pal.accent.opacity(0.75)))
        .on_click(move |_, _, cx| {
            let id = id_click.clone();
            st_sel.update(cx, |s, cx| {
                s.store.select_asset(Some(id));
                cx.notify();
            });
        })
        .child(render_asset_thumbnail(rec, local_path, 28.0, &pal))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                        .truncate()
                        .child(rec.title.clone()),
                )
                .when(!rec.tags.is_empty(), |col| {
                    col.child(
                        div()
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
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .children(render_sensitivity_and_storage_badges(rec, locale, &pal))
                .child(
                    div()
                        .pl_1p5()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(size_text),
                ),
        )
        .test_support()
        .into_any_element()
}

pub(super) fn render_assets_collection(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets_state = &store.assets;
    let scope_root = store.resolved_asset_dir(assets_state.scope);
    let selected_id = assets_state.selected_asset_id.clone();
    let view_mode = assets_state.view_mode;

    if assets_state.items.is_empty() {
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
                        Icon::new(LucideIcon::Layers)
                            .size(pal.icon(28.0))
                            .text_color(pal.accent),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(pal.text_primary)
                            .child(tr(
                                locale,
                                "No assets in this scope yet",
                                "当前作用域暂无资产",
                            )),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.xs)
                            .text_color(pal.text_muted)
                            .child(tr(
                                locale,
                                "Import files or images, drag & drop items here, or switch Global / Project / Session scope.",
                                "点击“导入文件”、直接拖入本地文件/图片，或切换 全局 / 项目 / 会话 作用域。",
                            )),
                    ),
            )
            .into_any_element();
    }

    let cards_or_rows: AnyElement = match view_mode {
        AssetViewMode::Card => h_flex()
            .id("assets-card-grid")
            .w_full()
            .items_start()
            .gap_3()
            .flex_wrap()
            .children(assets_state.items.iter().map(|rec| {
                let local_path = scope_root
                    .as_deref()
                    .and_then(|root| rec.resolved_local_path(root));
                render_asset_card(
                    app_state,
                    rec,
                    local_path,
                    selected_id.as_deref() == Some(rec.id.as_str()),
                    locale,
                    palette,
                )
            }))
            .test_support()
            .into_any_element(),
        AssetViewMode::List => v_flex()
            .id("assets-list-view")
            .w_full()
            .gap_1p5()
            .children(assets_state.items.iter().map(|rec| {
                let local_path = scope_root
                    .as_deref()
                    .and_then(|root| rec.resolved_local_path(root));
                render_asset_list_row(
                    app_state,
                    rec,
                    local_path,
                    selected_id.as_deref() == Some(rec.id.as_str()),
                    locale,
                    palette,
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
        .p_4()
        .child(cards_or_rows)
        .into_any_element()
}
