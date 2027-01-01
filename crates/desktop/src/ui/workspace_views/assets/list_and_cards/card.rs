//! Responsive asset tiles. A stable preview area keeps captions aligned across file types.
use super::*;

pub(super) const GAP: f32 = 16.0;

pub(super) struct Grid {
    pub(super) columns: usize,
    preview_height: f32,
}

impl Grid {
    pub(super) fn new(available: f32) -> Self {
        // Keep sparse rows the same width as full rows, including beside the inspector.
        let columns = ((available + GAP) / (272.0 + GAP)).floor().max(1.0) as usize;
        let tile_width = (available + GAP) / columns as f32 - GAP;
        Self {
            columns,
            preview_height: (tile_width * 9.0 / 16.0).clamp(128.0, 210.0),
        }
    }
}

fn preview(
    rec: &AssetRecord,
    path: Option<PathBuf>,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let icon = kind_icon(rec.kind);
    let tint = pal.accent;
    let size = pal.icon(28.0);
    if rec.sensitivity == Sensitivity::Secret {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::new(LucideIcon::Lock)
                    .size(size)
                    .text_color(pal.text_muted),
            )
            .into_any_element();
    }
    if is_renderable_image_asset(rec, path.as_ref())
        && let Some(path) = path
    {
        return img(path)
            .size_full()
            .object_fit(ObjectFit::Contain)
            .with_fallback(move || {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(size).text_color(tint))
                    .into_any_element()
            })
            .into_any_element();
    }
    let attrs = if rec.kind == AssetKind::Entity {
        card_entity_attr_chips(rec)
    } else {
        Vec::new()
    };
    let excerpt = card_content_excerpt(rec);
    let subtype = rec
        .attrs_json
        .get("type")
        .or_else(|| rec.attrs_json.get("entity_type"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let label = subtype.unwrap_or_else(|| kind_label(rec.kind, locale));
    let tags = rec
        .tags
        .iter()
        .take(3)
        .map(|t| format!("#{t}"))
        .collect::<Vec<_>>()
        .join("  ");
    v_flex()
        .size_full()
        .min_w_0()
        .p_4()
        .gap_2()
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(Icon::new(icon).size(pal.controls.icon_md).text_color(tint))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_primary)
                        .child(label.to_owned()),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .gap_1()
                .when_some(excerpt, |col, text| {
                    col.child(
                        div()
                            .w_full()
                            .text_size(pal.fonts.xs)
                            .when(rec.kind == AssetKind::Snippet, |d| {
                                d.font_family(pal.mono_font_family)
                            })
                            .text_color(pal.text_secondary)
                            .child(text),
                    )
                })
                .children(attrs.into_iter().map(|(key, value)| {
                    div()
                        .w_full()
                        .truncate()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_secondary)
                        .child(format!("{key}  {value}"))
                })),
        )
        .when(!tags.is_empty(), |col| {
            col.child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .child(tags),
            )
        })
        .into_any_element()
}

fn card_content_excerpt(rec: &AssetRecord) -> Option<String> {
    if !rec.summary.trim().is_empty() {
        let s = plain_text_summary_preview(&rec.summary, 110);
        if !s.is_empty() {
            return Some(s);
        }
    }
    if let Some(ref inline) = rec.inline_text
        && !inline.trim().is_empty()
    {
        let preview = plain_text_summary_preview(inline, 120);
        if !preview.is_empty() {
            return Some(preview);
        }
    }
    None
}

fn card_entity_attr_chips(rec: &AssetRecord) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in &rec.attrs_json {
        if k == "type" || k == "entity_type" {
            continue;
        }
        let val = match v {
            serde_json::Value::String(s) => s.trim().to_owned(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if !val.is_empty() {
            out.push((k.clone(), val));
            if out.len() >= 3 {
                break;
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render(
    grid: &Grid,
    app_state: &Entity<AppState>,
    rec: &AssetRecord,
    local_path: Option<PathBuf>,
    selected: bool,
    show_checkbox: bool,
    show_scope_badge: bool,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let id_click = rec.id.clone();
    let dbl_path = local_path.clone();
    let st_sel = app_state.clone();
    let st_ctx = app_state.clone();
    let rec_ctx = rec.clone();
    let path_ctx = local_path.clone();
    let group: gpui_kit::SharedString = format!("asset-actions-{}", rec.id).into();
    let cover = preview(rec, local_path, locale, &pal);
    let meta = compact_asset_meta_line(rec, locale);
    let meta = if show_scope_badge {
        format!("{} · {meta}", scope_label(rec.scope, locale))
    } else {
        meta
    };
    let bg = if selected {
        pal.accent_soft
    } else {
        pal.bg_surface
    };

    v_flex()
        .id(ElementId::Name(format!("asset-card-{}", rec.id).into()))
        .w_full()
        .aria_label(rec.title.clone())
        .aria_selected(selected)
        .group(group.clone())
        .min_w_0()
        .overflow_hidden()
        .cursor_pointer()
        .rounded_lg()
        .bg(bg)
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
            let dbl = event.click_count() >= 2;
            let p_open = dbl_path.clone();
            st_sel.update(cx, |s, cx| {
                if dbl {
                    if let Some(p) = p_open.filter(|p| p.is_file()) {
                        s.store.open_asset_externally(&p);
                    } else {
                        s.store.start_editing_asset(&id);
                    }
                } else {
                    let eff_ctrl = ctrl_or_cmd || s.store.assets.multi_select_mode;
                    s.store.handle_asset_item_click(&id, eff_ctrl, shift);
                }
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            open_asset_row_context_menu(
                &st_ctx,
                &rec_ctx,
                path_ctx.clone(),
                ev.position,
                locale,
                window,
                cx,
            );
        })
        .child(
            div()
                .id(ElementId::Name(format!("asset-preview-{}", rec.id).into()))
                .relative()
                .w_full()
                .h(px(grid.preview_height))
                .flex_shrink_0()
                .overflow_hidden()
                .bg(pal.bg_sidebar)
                .border_b_1()
                .border_color(pal.border_subtle)
                .child(cover)
                .test_support(),
        )
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .px_3()
                .pt_2p5()
                .pb_2()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .when(show_checkbox, |row| {
                            row.child(render_asset_select_checkbox(
                                app_state, &rec.id, selected, palette,
                            ))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(pal.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(pal.text_primary)
                                .child(rec.title.clone()),
                        )
                        .when(rec.sensitivity == Sensitivity::Secret, |row| {
                            row.child(render_secret_chip(locale, &pal))
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .relative()
                        .items_center()
                        .h(pal.controls.compact_h)
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(meta),
                        )
                        .child(
                            div()
                                .absolute()
                                .right_0()
                                .top_0()
                                .pl_1()
                                .bg(bg)
                                .when(!selected, |d| {
                                    d.opacity(0.).group_hover(group, |style| style.opacity(1.0))
                                })
                                .child(render_asset_quick_actions(
                                    app_state, rec, locale, palette, cx,
                                )),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}
