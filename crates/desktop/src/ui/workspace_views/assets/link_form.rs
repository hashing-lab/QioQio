//! Collapsible inline AssetLink creator form embedded inside the Asset Detail Drawer,
//! featuring live target asset search filtering and common relation presets.

use qioqio_assets::LinkState;

use super::super::*;

const RELATION_PRESETS: &[&str] = &[
    "relates_to",
    "owns",
    "contains",
    "depends_on",
    "references",
    "verifies",
    "derived_from",
];

#[allow(clippy::too_many_arguments)]
pub(super) fn render_add_link_form(
    app_state: &Entity<AppState>,
    src_id: &str,
    candidates: &[(String, String)],
    locale: Locale,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;
    let state_key = format!("assets-link-draft-{src_id}");
    let default_target = candidates
        .first()
        .map(|(id, _)| id.clone())
        .unwrap_or_default();
    let target_state = window.use_keyed_state(
        ElementId::Name(format!("{state_key}-dst").into()),
        cx,
        |_, _| default_target.clone(),
    );
    let link_state_val = window.use_keyed_state(
        ElementId::Name(format!("{state_key}-st").into()),
        cx,
        |_, _| LinkState::Discovered,
    );
    let dst_search_input = window.use_keyed_state(
        ElementId::Name(format!("{state_key}-dst-q").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "Filter target assets…",
                "搜索目标资产…",
            ))
        },
    );
    let rel_input = window.use_keyed_state(
        ElementId::Name(format!("{state_key}-rel").into()),
        cx,
        |window, cx| {
            let mut inp = InputState::new(window, cx);
            inp.set_value("relates_to", window, cx);
            inp
        },
    );
    let note_input = window.use_keyed_state(
        ElementId::Name(format!("{state_key}-note").into()),
        cx,
        InputState::new,
    );

    let filter_q = dst_search_input.read(cx).value().trim().to_ascii_lowercase();
    let filtered_candidates: Vec<(String, String)> = if filter_q.is_empty() {
        candidates.to_vec()
    } else {
        candidates
            .iter()
            .filter(|(id, title)| {
                title.to_ascii_lowercase().contains(&filter_q)
                    || id.to_ascii_lowercase().contains(&filter_q)
            })
            .cloned()
            .collect()
    };

    let mut chosen_dst = target_state.read(cx).clone();
    if !filtered_candidates.iter().any(|(id, _)| id == &chosen_dst) {
        chosen_dst = filtered_candidates
            .first()
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
    }
    let chosen_state = *link_state_val.read(cx);
    let cur_rel = rel_input.read(cx).value().trim().to_owned();

    let st_cancel = app_state.clone();
    let st_save = app_state.clone();
    let src_owned = src_id.to_owned();
    let dst_for_save = chosen_dst.clone();
    let rel_for_save = rel_input.clone();
    let note_for_save = note_input.clone();

    v_flex()
        .id("assets-link-create-form")
        .w_full()
        .p_2p5()
        .gap_2()
        .rounded_lg()
        .bg(pal.bg_canvas)
        .border_1()
        .border_color(pal.accent.opacity(0.45))
        .when(candidates.is_empty(), |col| {
            col.child(
                div()
                    .text_size(pal.fonts.micro)
                    .text_color(pal.text_muted)
                    .child(tr(
                        locale,
                        "Add at least one more asset in this scope to create a link.",
                        "当前作用域需至少包含两个资产方可创建关联。",
                    )),
            )
        })
        .when(!candidates.is_empty(), |col| {
            col.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(format!(
                                "{} ({}/{})",
                                tr(locale, "Target Asset", "目标资产"),
                                filtered_candidates.len(),
                                candidates.len()
                            )),
                    )
                    .child(
                        div()
                            .id("assets-link-dst-search")
                            .w_full()
                            .child(Input::new(&dst_search_input).cleanable(true))
                            .test_support(),
                    )
                    .child(
                        div()
                            .id("assets-link-dst-scroll")
                            .w_full()
                            .max_h(px(120.0))
                            .overflow_y_scrollbar()
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1()
                                    .flex_wrap()
                                    .children(filtered_candidates.iter().map(|(cid, ctitle)| {
                                        let active = chosen_dst == *cid;
                                        let cid_click = cid.clone();
                                        let ts = target_state.clone();
                                        action_button(
                                            ElementId::Name(format!("assets-link-dst-{cid}").into()),
                                            ctitle.clone(),
                                            if active {
                                                ControlTone::Primary
                                            } else {
                                                ControlTone::Ghost
                                            },
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let next = cid_click.clone();
                                            ts.update(cx, |v, cx| {
                                                *v = next;
                                                cx.notify();
                                            });
                                        })
                                    })),
                            ),
                    ),
            )
            // Quick relation presets
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .flex_wrap()
                    .children(RELATION_PRESETS.iter().map(|&preset| {
                        let rel_inp = rel_input.clone();
                        let active = cur_rel == preset;
                        action_button(
                            ElementId::Name(format!("assets-link-rel-preset-{preset}").into()),
                            preset,
                            if active {
                                ControlTone::Secondary
                            } else {
                                ControlTone::Ghost
                            },
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, window, cx| {
                            rel_inp.update(cx, |i, cx| {
                                i.set_value(preset, window, cx);
                            });
                        })
                    })),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(locale, "Relation", "关系类型")),
                            )
                            .child(
                                div()
                                    .id("assets-link-rel-input")
                                    .w_full()
                                    .child(with_input_edit_context_menu(
                                        Input::new(&rel_input),
                                        &rel_input,
                                        app_state,
                                    ))
                                    .test_support(),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(locale, "Note", "备注")),
                            )
                            .child(
                                div()
                                    .id("assets-link-note-input")
                                    .w_full()
                                    .child(with_input_edit_context_menu(
                                        Input::new(&note_input),
                                        &note_input,
                                        app_state,
                                    ))
                                    .test_support(),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_wrap()
                            .children(
                                [
                                    LinkState::Discovered,
                                    LinkState::Untested,
                                    LinkState::Verified,
                                    LinkState::Failed,
                                ]
                                .into_iter()
                                .map(|st_opt| {
                                    let ls = link_state_val.clone();
                                    action_button(
                                        ElementId::Name(
                                            format!("assets-link-st-{}", st_opt.as_str()).into(),
                                        ),
                                        super::graph_view::link_state_label(st_opt, locale),
                                        if chosen_state == st_opt {
                                            ControlTone::Secondary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        ls.update(cx, |v, cx| {
                                            *v = st_opt;
                                            cx.notify();
                                        });
                                    })
                                }),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                action_button(
                                    "assets-link-create-cancel",
                                    tr(locale, "Cancel", "取消"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.assets.link_draft_open = false;
                                        s.store.assets.link_draft_src_id = None;
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "assets-link-create-submit",
                                    tr(locale, "Add Link", "保存关联"),
                                    ControlTone::Primary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(dst_for_save.is_empty())
                                .on_click(move |_, window, cx| {
                                    let rel = rel_for_save.read(cx).value().to_string();
                                    let note = note_for_save.read(cx).value().to_string();
                                    let src = src_owned.clone();
                                    let dst = dst_for_save.clone();
                                    let ok = st_save.update(cx, |s, cx| {
                                        let res = s.store.upsert_asset_link(
                                            &src,
                                            &rel,
                                            &dst,
                                            chosen_state,
                                            note,
                                        );
                                        cx.notify();
                                        res.is_ok()
                                    });
                                    if ok {
                                        note_for_save
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                    }
                                }),
                            ),
                    ),
            )
        })
        .test_support()
        .into_any_element()
}
