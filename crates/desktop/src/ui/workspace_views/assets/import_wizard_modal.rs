//! Structured CSV / JSON / JSONL Import & Entity-Link Mapping Wizard Modal.
//!
//! 100% domain-agnostic: lets users import tabular/JSON records into Asset Space as either a
//! single-entity table (with upsert dedup) or a multi-node directed graph (custom column -> node
//! templates + edge rules), with reusable templates saved under
//! `$QIOQIO_HOME/asset-import-templates/*.json`.

use gpui_kit::{FontWeight, MouseButton, PathPromptOptions};
use qioqio_assets::{
    AssetKind, AssetScope, EdgeMappingSpec, LinkState, NodeMappingSpec, Sensitivity,
    UpsertMatchPolicy,
};

use super::super::*;
use super::{badge_pill, kind_label, scope_label};
use crate::state::{StructuredImportMode, StructuredImportWizardState};
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, style_dialog_panel};
use crate::ui::motion;

pub fn render_structured_import_modal(
    app_state: &Entity<AppState>,
    wiz: &StructuredImportWizardState,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let pal = *palette;
    let locale = app_state.read(cx).store.active_locale();
    let gen_key = format!("assets-imp-wiz-{}", wiz.session_gen);

    let subtype_init = wiz.simple_subtype.clone();
    let tags_init = wiz.simple_static_tags.clone();
    let tpl_name_init = wiz.template_name.clone();

    let subtype_input = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-subtype").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder(tr(
                locale,
                "Optional attrs[\"type\"] subtype",
                "可选子类型（写入 attrs[\"type\"]）",
            ));
            s.set_value(subtype_init, window, cx);
            s
        },
    );
    let tags_input = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-tags").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder(tr(
                locale,
                "Static tags (comma-separated)",
                "附加标签（逗号分隔）",
            ));
            s.set_value(tags_init, window, cx);
            s
        },
    );
    let tpl_name_input = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-tpl").into()),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder(tr(
                locale,
                "Template name to save…",
                "输入模板名称以便复用…",
            ));
            s.set_value(tpl_name_init, window, cx);
            s
        },
    );
    // Multi-node quick-add inputs
    let node_alias_inp = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-na").into()),
        cx,
        |window, cx| InputState::new(window, cx).placeholder(tr(locale, "alias", "节点别名")),
    );
    let node_title_inp = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-nt").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(locale, "{col} or {a}:{b}", "{列名} 或 {a}:{b}"))
        },
    );
    let node_sub_inp = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-ns").into()),
        cx,
        |window, cx| InputState::new(window, cx).placeholder(tr(locale, "type", "子类型")),
    );
    let edge_src_inp = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-es").into()),
        cx,
        |window, cx| InputState::new(window, cx).placeholder(tr(locale, "src alias", "源别名")),
    );
    let edge_rel_inp = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-er").into()),
        cx,
        |window, cx| InputState::new(window, cx).placeholder(tr(locale, "relation", "关系类型")),
    );
    let edge_dst_inp = window.use_keyed_state(
        ElementId::Name(format!("{gen_key}-ed").into()),
        cx,
        |window, cx| InputState::new(window, cx).placeholder(tr(locale, "dst alias", "目标别名")),
    );

    let st_bg = app_state.clone();
    let st_close = app_state.clone();
    let st_close_btn = app_state.clone();
    let st_pick = app_state.clone();
    let st_save_tpl = app_state.clone();
    let st_run = app_state.clone();
    let st_add_node = app_state.clone();
    let st_add_edge = app_state.clone();

    let subtype_for_run = subtype_input.clone();
    let tags_for_run = tags_input.clone();
    let subtype_for_tpl = subtype_input.clone();
    let tags_for_tpl = tags_input.clone();
    let tpl_for_save = tpl_name_input.clone();

    let na_c = node_alias_inp.clone();
    let nt_c = node_title_inp.clone();
    let ns_c = node_sub_inp.clone();
    let es_c = edge_src_inp.clone();
    let er_c = edge_rel_inp.clone();
    let ed_c = edge_dst_inp.clone();

    let file_disp = wiz
        .source_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_else(|| tr(locale, "No file selected", "尚未选择数据文件"));
    let has_rows = !wiz.table.rows.is_empty();
    let mode_idx = match wiz.mode {
        StructuredImportMode::SimpleTable => 0,
        StructuredImportMode::MultiNodeGraph => 1,
    };
    let st_mode = app_state.clone();
    let vp = window.viewport_size();
    let modal_w = (vp.width - px(32.0)).min(px(760.0)).max(px(360.0));
    let modal_max_h = (vp.height - px(32.0)).min(px(710.0)).max(px(300.0));

    motion::animate_modal_backdrop(
        crate::ui::controls::clip_to_window_corners(
            div()
                .id("assets-import-wizard-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(pal.modal_scrim()),
            window,
            cx,
        )
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.close_structured_import_wizard();
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("assets-import-wizard-modal")
                    .w(modal_w)
                    .max_h(modal_max_h)
                    .map(|surface| style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Header
                    .child(
                        h_flex()
                            .w_full()
                            .px_5()
                            .py_3p5()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .border_b_1()
                            .border_color(pal.border_subtle)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(LucideIcon::Database)
                                            .size(pal.icon(16.0))
                                            .text_color(pal.accent),
                                    )
                                    .child(
                                        div()
                                            .text_size(pal.fonts.lg)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_primary)
                                            .child(tr(
                                                locale,
                                                "Structured Data Import (CSV / JSON / JSONL)",
                                                "结构化数据表导入（CSV / JSON / JSONL）",
                                            )),
                                    ),
                            )
                            .child(
                                icon_button(
                                    "assets-imp-wiz-close-x",
                                    LucideIcon::X,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_close.update(cx, |s, cx| {
                                        s.store.close_structured_import_wizard();
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    // Scrollable body
                    .child(
                        div()
                            .id("assets-imp-wiz-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .px_5()
                            .py_4()
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_3()
                                    // Step 1: File & Scope
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        action_button(
                                                            "assets-imp-wiz-pick-file",
                                                            tr(locale, "Choose CSV / JSON / JSONL…", "选择 CSV / JSON / JSONL 文件…"),
                                                            ControlTone::Secondary,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .icon(Icon::new(LucideIcon::Upload))
                                                        .on_click(move |_, _, cx| {
                                                            let rx = cx.prompt_for_paths(
                                                                PathPromptOptions {
                                                                    files: true,
                                                                    directories: false,
                                                                    multiple: false,
                                                                    prompt: Some(
                                                                        tr(
                                                                            locale,
                                                                            "Select a CSV, JSON, or JSONL dataset",
                                                                            "选择 CSV / JSON / JSONL 数据文件",
                                                                        )
                                                                        .into(),
                                                                    ),
                                                                },
                                                            );
                                                            let weak = st_pick.downgrade();
                                                            cx.spawn(async move |cx| {
                                                                if let Ok(Ok(Some(paths))) = rx.await
                                                                    && let Some(p) = paths.first()
                                                                {
                                                                    let p = p.clone();
                                                                    let _ = weak.update(cx, |s, cx| {
                                                                        s.store
                                                                            .load_structured_import_file(&p);
                                                                        cx.notify();
                                                                    });
                                                                }
                                                            })
                                                            .detach();
                                                        }),
                                                    )
                                                    .child(
                                                        div()
                                                            .font_family(pal.mono_font_family)
                                                            .text_size(pal.fonts.xs)
                                                            .text_color(pal.text_primary)
                                                            .child(file_disp.to_owned()),
                                                    )
                                                    .when(has_rows, |r| {
                                                        let rows_lbl = match locale {
                                                            Locale::ZhCn => format!(
                                                                "{} 行 · {} 列",
                                                                wiz.table.rows.len(),
                                                                wiz.table.columns.len()
                                                            ),
                                                            Locale::EnUs => format!(
                                                                "{} rows · {} cols",
                                                                wiz.table.rows.len(),
                                                                wiz.table.columns.len()
                                                            ),
                                                        };
                                                        r.child(badge_pill(
                                                            &rows_lbl,
                                                            pal.accent,
                                                            pal.accent_soft,
                                                            &pal,
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .children(
                                                        [
                                                            AssetScope::Project,
                                                            AssetScope::Session,
                                                            AssetScope::Global,
                                                        ]
                                                        .into_iter()
                                                        .map(|sc| {
                                                            let st_sc = app_state.clone();
                                                            let avail = app_state
                                                                .read(cx)
                                                                .store
                                                                .resolved_asset_dir(sc)
                                                                .is_some();
                                                            action_button(
                                                                ElementId::Name(
                                                                    format!(
                                                                        "assets-imp-scope-{}",
                                                                        sc.as_str()
                                                                    )
                                                                    .into(),
                                                                ),
                                                                scope_label(sc, locale),
                                                                ControlTone::Ghost,
                                                                ControlSize::Compact,
                                                                palette,
                                                            )
                                                            .selected(wiz.scope == sc)
                                                            .disabled(!avail)
                                                            .on_click(move |_, _, cx| {
                                                                st_sc.update(cx, |s, cx| {
                                                                    if let Some(w) = s
                                                                        .store
                                                                        .assets
                                                                        .import_wizard
                                                                        .as_mut()
                                                                    {
                                                                        w.scope = sc;
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            })
                                                        }),
                                                    ),
                                            ),
                                    )
                                    // Step 2: Saved Mapping Templates
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .p_2()
                                            .gap_1p5()
                                            .items_center()
                                            .justify_between()
                                            .flex_wrap()
                                            .rounded_md()
                                            .bg(pal.bg_canvas)
                                            .border_1()
                                            .border_color(pal.border_subtle)
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .flex_wrap()
                                                    .child(
                                                        div()
                                                            .text_size(pal.fonts.micro)
                                                            .text_color(pal.text_muted)
                                                            .child(tr(locale, "Templates:", "复用模板：")),
                                                    )
                                                    .when(wiz.saved_templates.is_empty(), |r| {
                                                        r.child(
                                                            div()
                                                                .text_size(pal.fonts.micro)
                                                                .text_color(pal.text_muted)
                                                                .child(tr(locale, "None saved yet", "暂无已保存模板")),
                                                        )
                                                    })
                                                    .children(wiz.saved_templates.iter().map(|t| {
                                                        let tl = t.clone();
                                                        let st_ld = app_state.clone();
                                                        let st_del_tpl = app_state.clone();
                                                        let tl_del = t.clone();
                                                        h_flex()
                                                            .items_center()
                                                            .gap_0p5()
                                                            .child(
                                                                action_button(
                                                                    ElementId::Name(
                                                                        format!("assets-imp-tpl-{t}")
                                                                            .into(),
                                                                    ),
                                                                    t.clone(),
                                                                    if wiz.template_name == *t {
                                                                        ControlTone::Secondary
                                                                    } else {
                                                                        ControlTone::Ghost
                                                                    },
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .on_click(move |_, _, cx| {
                                                                    let name = tl.clone();
                                                                    st_ld.update(cx, |s, cx| {
                                                                        let _ = s
                                                                            .store
                                                                            .load_structured_import_template(
                                                                                &name,
                                                                            );
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                            )
                                                            .child(
                                                                icon_button(
                                                                    ElementId::Name(
                                                                        format!("assets-imp-tpl-del-{t}")
                                                                            .into(),
                                                                    ),
                                                                    LucideIcon::X,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .on_click(move |_, _, cx| {
                                                                    let name = tl_del.clone();
                                                                    st_del_tpl.update(cx, |s, cx| {
                                                                        s.store
                                                                            .delete_structured_import_template(
                                                                                &name,
                                                                            );
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                            )
                                                    })),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .id("assets-imp-tpl-name")
                                                            .w(px(150.0))
                                                            .child(Input::new(&tpl_name_input))
                                                            .test_support(),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "assets-imp-save-tpl",
                                                            tr(locale, "Save Template", "保存模板"),
                                                            ControlTone::Ghost,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let name = tpl_for_save
                                                                .read(cx)
                                                                .value()
                                                                .to_string();
                                                            let sub = subtype_for_tpl
                                                                .read(cx)
                                                                .value()
                                                                .to_string();
                                                            let tags = tags_for_tpl
                                                                .read(cx)
                                                                .value()
                                                                .to_string();
                                                            st_save_tpl.update(cx, |s, cx| {
                                                                if let Some(w) = s
                                                                    .store
                                                                    .assets
                                                                    .import_wizard
                                                                    .as_mut()
                                                                {
                                                                    w.simple_subtype = sub;
                                                                    w.simple_static_tags = tags;
                                                                }
                                                                let _ = s
                                                                    .store
                                                                    .save_structured_import_template(
                                                                        &name,
                                                                    );
                                                                cx.notify();
                                                            });
                                                        }),
                                                    ),
                                            ),
                                    )
                                    // Mode switcher
                                    .child(segmented_control(
                                        "assets-imp-mode-switch",
                                        vec![
                                            SegmentedOption {
                                                id: "assets-imp-mode-simple".into(),
                                                label: tr(
                                                    locale,
                                                    "Single-Entity Table (Upsert)",
                                                    "单实体表导入（去重合并）",
                                                )
                                                .into(),
                                                icon: Some(LucideIcon::List),
                                            },
                                            SegmentedOption {
                                                id: "assets-imp-mode-graph".into(),
                                                label: tr(
                                                    locale,
                                                    "Multi-Node Graph Extraction",
                                                    "多节点拆图与自动连边",
                                                )
                                                .into(),
                                                icon: Some(LucideIcon::GitFork),
                                            },
                                        ],
                                        mode_idx,
                                        ControlSize::Compact,
                                        palette,
                                        move |idx, _, cx| {
                                            let next = if idx == 0 {
                                                StructuredImportMode::SimpleTable
                                            } else {
                                                StructuredImportMode::MultiNodeGraph
                                            };
                                            st_mode.update(cx, |s, cx| {
                                                if let Some(w) =
                                                    s.store.assets.import_wizard.as_mut()
                                                {
                                                    w.mode = next;
                                                }
                                                cx.notify();
                                            });
                                        },
                                    ))
                                    // Simple Table configuration
                                    .when(wiz.mode == StructuredImportMode::SimpleTable, |col| {
                                        col.child(
                                            v_flex()
                                                .w_full()
                                                .pt_3()
                                                .gap_2p5()
                                                .border_t_1()
                                                .border_color(pal.border_subtle)
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .flex_wrap()
                                                        .child(
                                                            div()
                                                                .text_size(pal.fonts.micro)
                                                                .text_color(pal.text_muted)
                                                                .child(tr(locale, "Kind:", "类型：")),
                                                        )
                                                        .children(
                                                            [
                                                                AssetKind::Entity,
                                                                AssetKind::Document,
                                                                AssetKind::Note,
                                                                AssetKind::Snippet,
                                                            ]
                                                            .into_iter()
                                                            .map(|k| {
                                                                let st_k = app_state.clone();
                                                                action_button(
                                                                    ElementId::Name(
                                                                        format!(
                                                                            "assets-imp-kind-{}",
                                                                            k.as_str()
                                                                        )
                                                                        .into(),
                                                                    ),
                                                                    kind_label(k, locale),
                                                                    ControlTone::Ghost,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .selected(wiz.simple_kind == k)
                                                                .on_click(move |_, _, cx| {
                                                                    st_k.update(cx, |s, cx| {
                                                                        if let Some(w) = s
                                                                            .store
                                                                            .assets
                                                                            .import_wizard
                                                                            .as_mut()
                                                                        {
                                                                            w.simple_kind = k;
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                })
                                                            }),
                                                        ),
                                                )
                                                .when(!wiz.table.columns.is_empty(), |box_el| {
                                                    box_el
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .flex_wrap()
                                                                .child(
                                                                    div()
                                                                        .text_size(pal.fonts.micro)
                                                                        .text_color(pal.text_muted)
                                                                        .child(tr(
                                                                            locale,
                                                                            "Title Column:",
                                                                            "标题列：",
                                                                        )),
                                                                )
                                                                .children(
                                                                    wiz.table.columns.iter().map(
                                                                        |c| {
                                                                            let cc = c.clone();
                                                                            let st_c =
                                                                                app_state.clone();
                                                                            action_button(
                                                                                ElementId::Name(
                                                                                    format!("imp-tcol-{c}")
                                                                                        .into(),
                                                                                ),
                                                                                c.clone(),
                                                                                ControlTone::Ghost,
                                                                                ControlSize::Compact,
                                                                                palette,
                                                                            )
                                                                            .selected(wiz.simple_title_col == *c)
                                                                            .on_click(move |_, _, cx| {
                                                                                let val = cc.clone();
                                                                                st_c.update(cx, |s, cx| {
                                                                                    if let Some(w) = s
                                                                                        .store
                                                                                        .assets
                                                                                        .import_wizard
                                                                                        .as_mut()
                                                                                    {
                                                                                        w.simple_title_col = val;
                                                                                    }
                                                                                    cx.notify();
                                                                                });
                                                                            })
                                                                        },
                                                                    ),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .flex_wrap()
                                                                .child(
                                                                    div()
                                                                        .text_size(pal.fonts.micro)
                                                                        .text_color(pal.text_muted)
                                                                        .child(tr(
                                                                            locale,
                                                                            "Dedup Key:",
                                                                            "去重主键：",
                                                                        )),
                                                                )
                                                                .child({
                                                                    let st_dt = app_state.clone();
                                                                    action_button(
                                                                        "imp-dedup-title",
                                                                        tr(locale, "By Title", "按标题"),
                                                                        if wiz.simple_dedup_attr.is_empty() {
                                                                            ControlTone::Secondary
                                                                        } else {
                                                                            ControlTone::Ghost
                                                                        },
                                                                        ControlSize::Compact,
                                                                        palette,
                                                                    )
                                                                    .on_click(move |_, _, cx| {
                                                                        st_dt.update(cx, |s, cx| {
                                                                            if let Some(w) = s
                                                                                .store
                                                                                .assets
                                                                                .import_wizard
                                                                                .as_mut()
                                                                            {
                                                                                w.simple_dedup_attr
                                                                                    .clear();
                                                                            }
                                                                            cx.notify();
                                                                        });
                                                                    })
                                                                })
                                                                .children(
                                                                    wiz.table
                                                                        .columns
                                                                        .iter()
                                                                        .take(8)
                                                                        .map(|c| {
                                                                            let cc = c.clone();
                                                                            let st_d =
                                                                                app_state.clone();
                                                                            action_button(
                                                                                ElementId::Name(
                                                                                    format!("imp-dedup-{c}")
                                                                                        .into(),
                                                                                ),
                                                                                c.clone(),
                                                                                if wiz.simple_dedup_attr == *c {
                                                                                    ControlTone::Secondary
                                                                                } else {
                                                                                    ControlTone::Ghost
                                                                                },
                                                                                ControlSize::Compact,
                                                                                palette,
                                                                            )
                                                                            .on_click(move |_, _, cx| {
                                                                                let val = cc.clone();
                                                                                st_d.update(cx, |s, cx| {
                                                                                    if let Some(w) = s
                                                                                        .store
                                                                                        .assets
                                                                                        .import_wizard
                                                                                        .as_mut()
                                                                                    {
                                                                                        w.simple_dedup_attr = val;
                                                                                    }
                                                                                    cx.notify();
                                                                                });
                                                                            })
                                                                        }),
                                                                ),
                                                        )
                                                })
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .child(Input::new(&subtype_input)),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .child(Input::new(&tags_input)),
                                                        ),
                                                ),
                                        )
                                    })
                                    // Multi-node graph mapping configuration
                                    .when(
                                        wiz.mode == StructuredImportMode::MultiNodeGraph,
                                        |col| {
                                            col.child(
                                                v_flex()
                                                    .w_full()
                                                    .p_3()
                                                    .gap_2()
                                                    .rounded_lg()
                                                    .bg(pal.bg_canvas)
                                                    .border_1()
                                                    .border_color(pal.border_subtle)
                                                    .child(
                                                        div()
                                                            .text_size(pal.fonts.micro)
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(pal.text_secondary)
                                                            .child(tr(
                                                                locale,
                                                                "Entity Node Rules (per row, auto-deduped by title)",
                                                                "实体节点提取规则（每行自动按标题去重合并）",
                                                            )),
                                                    )
                                                    .children(
                                                        wiz.spec.nodes.iter().enumerate().map(
                                                            |(idx, node)| {
                                                                let st_rm = app_state.clone();
                                                                h_flex()
                                                                    .w_full()
                                                                    .px_2()
                                                                    .py_1()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .rounded_md()
                                                                    .bg(pal.bg_surface)
                                                                    .border_1()
                                                                    .border_color(pal.border_subtle)
                                                                    .child(
                                                                        h_flex()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .items_center()
                                                                            .gap_1p5()
                                                                            .child(badge_pill(
                                                                                &node.alias,
                                                                                pal.accent,
                                                                                pal.accent_soft,
                                                                                &pal,
                                                                            ))
                                                                            .child(
                                                                                div()
                                                                                    .font_family(pal.mono_font_family)
                                                                                    .text_size(pal.fonts.micro)
                                                                                    .text_color(pal.text_primary)
                                                                                    .truncate()
                                                                                    .child(node.title_template.clone()),
                                                                            )
                                                                            .when_some(
                                                                                node.subtype.clone(),
                                                                                |r, sub| {
                                                                                    r.child(badge_pill(
                                                                                        &format!("type={sub}"),
                                                                                        pal.text_secondary,
                                                                                        pal.bg_canvas,
                                                                                        &pal,
                                                                                    ))
                                                                                },
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        icon_button(
                                                                            ElementId::Name(
                                                                                format!("imp-node-rm-{idx}")
                                                                                    .into(),
                                                                            ),
                                                                            LucideIcon::X,
                                                                            ControlSize::Compact,
                                                                            palette,
                                                                        )
                                                                        .on_click(move |_, _, cx| {
                                                                            st_rm.update(cx, |s, cx| {
                                                                                if let Some(w) = s
                                                                                    .store
                                                                                    .assets
                                                                                    .import_wizard
                                                                                    .as_mut()
                                                                                    && idx < w.spec.nodes.len()
                                                                                {
                                                                                    w.spec.nodes.remove(idx);
                                                                                }
                                                                                cx.notify();
                                                                            });
                                                                        }),
                                                                    )
                                                            },
                                                        ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .w_full()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(div().w(px(110.0)).child(Input::new(&node_alias_inp)))
                                                            .child(div().flex_1().child(Input::new(&node_title_inp)))
                                                            .child(div().w(px(120.0)).child(Input::new(&node_sub_inp)))
                                                            .child(
                                                                action_button(
                                                                    "imp-node-add",
                                                                    tr(locale, "+ Node", "+ 节点"),
                                                                    ControlTone::Secondary,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    let alias = na_c.read(cx).value().trim().to_owned();
                                                                    let tpl = nt_c.read(cx).value().trim().to_owned();
                                                                    let sub = ns_c.read(cx).value().trim().to_owned();
                                                                    if alias.is_empty() || tpl.is_empty() {
                                                                        return;
                                                                    }
                                                                    st_add_node.update(cx, |s, cx| {
                                                                        if let Some(w) = s.store.assets.import_wizard.as_mut() {
                                                                            w.spec.nodes.push(NodeMappingSpec {
                                                                                alias,
                                                                                kind: AssetKind::Entity,
                                                                                title_template: tpl,
                                                                                summary_template: String::new(),
                                                                                subtype: (!sub.is_empty()).then_some(sub),
                                                                                attr_columns: w.table.columns.clone(),
                                                                                tag_columns: Vec::new(),
                                                                                static_tags: Vec::new(),
                                                                                dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                                                                                sensitivity: Sensitivity::Normal,
                                                                            });
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                    na_c.update(cx, |i, cx| i.set_value("", window, cx));
                                                                    nt_c.update(cx, |i, cx| i.set_value("", window, cx));
                                                                    ns_c.update(cx, |i, cx| i.set_value("", window, cx));
                                                                }),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .pt_1()
                                                            .text_size(pal.fonts.micro)
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(pal.text_secondary)
                                                            .child(tr(
                                                                locale,
                                                                "Directed Edge Rules (src --rel--> dst)",
                                                                "有向关系边规则（源别名 --关系--> 目标别名）",
                                                            )),
                                                    )
                                                    .children(
                                                        wiz.spec.edges.iter().enumerate().map(
                                                            |(idx, edge)| {
                                                                let st_rm = app_state.clone();
                                                                h_flex()
                                                                    .w_full()
                                                                    .px_2()
                                                                    .py_1()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .rounded_md()
                                                                    .bg(pal.bg_surface)
                                                                    .border_1()
                                                                    .border_color(pal.border_subtle)
                                                                    .child(
                                                                        div()
                                                                            .font_family(pal.mono_font_family)
                                                                            .text_size(pal.fonts.micro)
                                                                            .text_color(pal.text_primary)
                                                                            .child(format!(
                                                                                "{} --({})--> {}",
                                                                                edge.src_alias,
                                                                                edge.rel,
                                                                                edge.dst_alias
                                                                            )),
                                                                    )
                                                                    .child(
                                                                        icon_button(
                                                                            ElementId::Name(
                                                                                format!("imp-edge-rm-{idx}")
                                                                                    .into(),
                                                                            ),
                                                                            LucideIcon::X,
                                                                            ControlSize::Compact,
                                                                            palette,
                                                                        )
                                                                        .on_click(move |_, _, cx| {
                                                                            st_rm.update(cx, |s, cx| {
                                                                                if let Some(w) = s
                                                                                    .store
                                                                                    .assets
                                                                                    .import_wizard
                                                                                    .as_mut()
                                                                                    && idx < w.spec.edges.len()
                                                                                {
                                                                                    w.spec.edges.remove(idx);
                                                                                }
                                                                                cx.notify();
                                                                            });
                                                                        }),
                                                                    )
                                                            },
                                                        ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .w_full()
                                                            .gap_1p5()
                                                            .items_center()
                                                            .child(div().w(px(120.0)).child(Input::new(&edge_src_inp)))
                                                            .child(div().flex_1().child(Input::new(&edge_rel_inp)))
                                                            .child(div().w(px(120.0)).child(Input::new(&edge_dst_inp)))
                                                            .child(
                                                                action_button(
                                                                    "imp-edge-add",
                                                                    tr(locale, "+ Edge", "+ 关系边"),
                                                                    ControlTone::Secondary,
                                                                    ControlSize::Compact,
                                                                    palette,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    let s_a = es_c.read(cx).value().trim().to_owned();
                                                                    let rel = er_c.read(cx).value().trim().to_owned();
                                                                    let d_a = ed_c.read(cx).value().trim().to_owned();
                                                                    if s_a.is_empty() || rel.is_empty() || d_a.is_empty() {
                                                                        return;
                                                                    }
                                                                    st_add_edge.update(cx, |s, cx| {
                                                                        if let Some(w) = s.store.assets.import_wizard.as_mut() {
                                                                            w.spec.edges.push(EdgeMappingSpec {
                                                                                src_alias: s_a,
                                                                                rel,
                                                                                dst_alias: d_a,
                                                                                state: LinkState::Discovered,
                                                                                note_template: String::new(),
                                                                            });
                                                                        }
                                                                        cx.notify();
                                                                    });
                                                                    es_c.update(cx, |i, cx| i.set_value("", window, cx));
                                                                    er_c.update(cx, |i, cx| i.set_value("", window, cx));
                                                                    ed_c.update(cx, |i, cx| i.set_value("", window, cx));
                                                                }),
                                                            ),
                                                    ),
                                            )
                                        },
                                    )
                                    // Live preview table (first 4 rows)
                                    .when(has_rows, |col| {
                                        let preview_cols: Vec<String> =
                                            wiz.table.columns.iter().take(6).cloned().collect();
                                        col.child(
                                            v_flex()
                                                .w_full()
                                                .rounded_md()
                                                .bg(pal.bg_canvas)
                                                .border_1()
                                                .border_color(pal.border_subtle)
                                                .overflow_hidden()
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .px_2()
                                                        .py_1()
                                                        .gap_2()
                                                        .bg(pal.bg_surface)
                                                        .rounded_tl(px(5.0))
                                                        .rounded_tr(px(5.0))
                                                        .border_b_1()
                                                        .border_color(pal.border_subtle)
                                                        .children(preview_cols.iter().map(|c| {
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .font_family(pal.mono_font_family)
                                                                .text_size(pal.fonts.micro)
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(pal.text_muted)
                                                                .child(c.clone())
                                                        })),
                                                )
                                                .children(wiz.table.rows.iter().take(4).enumerate().map(
                                                    |(ridx, row)| {
                                                        h_flex()
                                                            .w_full()
                                                            .px_2()
                                                            .py_1()
                                                            .gap_2()
                                                            .when(ridx > 0, |r| {
                                                                r.border_t_1()
                                                                    .border_color(pal.border_subtle)
                                                            })
                                                            .children(preview_cols.iter().map(|c| {
                                                                let val = row
                                                                    .get(c)
                                                                    .cloned()
                                                                    .unwrap_or_default();
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .font_family(pal.mono_font_family)
                                                                    .text_size(pal.fonts.micro)
                                                                    .text_color(pal.text_primary)
                                                                    .child(val)
                                                            }))
                                                    },
                                                )),
                                        )
                                    })
                                    // Optional report or error banner
                                    .when_some(wiz.last_error.clone(), |col, err| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .px_3()
                                                .py_2()
                                                .rounded_md()
                                                .bg(pal.danger_soft)
                                                .text_size(pal.fonts.xs)
                                                .text_color(pal.danger)
                                                .child(err),
                                        )
                                    })
                                    .when_some(wiz.last_report.clone(), |col, rep| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .px_3()
                                                .py_2()
                                                .rounded_md()
                                                .bg(pal.success_soft)
                                                .text_size(pal.fonts.xs)
                                                .text_color(pal.success)
                                                .child(match locale {
                                                    Locale::ZhCn => format!(
                                                        "完成：处理 {} 行，新建 {} 个节点，去重合并 {} 个节点，写入 {} 条关联边",
                                                        rep.rows_processed,
                                                        rep.nodes_created,
                                                        rep.nodes_updated,
                                                        rep.edges_upserted
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "Done: {} rows, {} created, {} merged, {} links",
                                                        rep.rows_processed,
                                                        rep.nodes_created,
                                                        rep.nodes_updated,
                                                        rep.edges_upserted
                                                    ),
                                                }),
                                        )
                                    }),
                            ),
                    )
                    // Footer
                    .child(
                        h_flex()
                            .w_full()
                            .px_5()
                            .py_3()
                            .gap_2()
                            .justify_end()
                            .bg(pal.bg_surface_elevated)
                            .rounded_bl(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
                            .rounded_br(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
                            .border_t_1()
                            .border_color(pal.border_subtle)
                            .child(
                                action_button(
                                    "assets-import-wizard-close",
                                    tr(locale, "Close", "关闭"),
                                    ControlTone::Ghost,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_close_btn.update(cx, |s, cx| {
                                        s.store.close_structured_import_wizard();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "assets-import-wizard-run",
                                    tr(locale, "Run import", "开始导入"),
                                    ControlTone::Primary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .disabled(!has_rows)
                                .on_click(move |_, _, cx| {
                                    let sub = subtype_for_run.read(cx).value().to_string();
                                    let tags = tags_for_run.read(cx).value().to_string();
                                    st_run.update(cx, |s, cx| {
                                        if let Some(w) = s.store.assets.import_wizard.as_mut() {
                                            w.simple_subtype = sub;
                                            w.simple_static_tags = tags;
                                        }
                                        let _ = s.store.execute_structured_import_wizard();
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .test_support(),
                "anim-assets-import-wizard-modal",
            )),
        "anim-assets-import-wizard-backdrop",
    )
}
