//! Collection actions stay above the results, independent of the inspector.
use super::*;

fn sort_menu(
    app_state: &Entity<AppState>,
    sort_order: AssetSortOrder,
    locale: Locale,
    compact: bool,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let pal = *palette;
    let st_sort = app_state.clone();
    FloatingPopover::new("assets-sort-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(4.0))
        .trigger(if compact {
            icon_button(
                "assets-sort-btn",
                LucideIcon::ArrowUpDown,
                ControlSize::Default,
                palette,
            )
            .accessibility_label(sort_label(sort_order, locale))
            .tooltip(sort_label(sort_order, locale))
        } else {
            action_button(
                "assets-sort-btn",
                sort_label(sort_order, locale),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(LucideIcon::ArrowUpDown))
        })
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_s = st_sort.clone();
            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .id("assets-sort-menu")
                        .w(px(176.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Sort By", "排序方式"),
                            &pal,
                        ))
                        .children(
                            [
                                AssetSortOrder::UpdatedDesc,
                                AssetSortOrder::TitleAsc,
                                AssetSortOrder::SizeDesc,
                                AssetSortOrder::KindAsc,
                            ]
                            .into_iter()
                            .map(|opt| {
                                let p_c = pop.clone();
                                let st_o = st_s.clone();
                                bubble_menu_row(
                                    ElementId::Name(format!("assets-sort-{}", opt.as_str()).into()),
                                    None,
                                    sort_label(opt, locale),
                                    None,
                                    None,
                                    sort_order == opt,
                                    None,
                                    &pal,
                                    move |window, cx| {
                                        p_c.update(cx, |p, cx| p.dismiss(window, cx));
                                        st_o.update(cx, |s, cx| {
                                            s.store.set_assets_sort_order(opt);
                                            cx.notify();
                                        });
                                    },
                                )
                            }),
                        ),
                    &pal,
                ),
                "anim-assets-sort-menu",
                Placement::Bottom,
            )
        })
}

fn import_menu(
    app_state: &Entity<AppState>,
    locale: Locale,
    write_scope_unavailable: bool,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let pal = *palette;
    let st_import_menu = app_state.clone();
    FloatingPopover::new("assets-import-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(4.0))
        .trigger(
            action_button(
                "assets-import-btn",
                tr(locale, "Import", "导入"),
                ControlTone::Primary,
                ControlSize::Default,
                palette,
            )
            .icon(Icon::new(LucideIcon::Upload))
            .disabled(write_scope_unavailable),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_copy = st_import_menu.clone();
            let st_ref = st_import_menu.clone();
            let st_dir = st_import_menu.clone();
            let st_wiz = st_import_menu.clone();
            let st_paste = st_import_menu.clone();
            let p1 = pop.clone();
            let p2 = pop.clone();
            let p3 = pop.clone();
            let p4 = pop.clone();
            let p5 = pop;
            motion::animate_popover_for(
                style_floating_bubble(
                    v_flex()
                        .id("assets-import-menu")
                        .w(px(248.0))
                        .p(px(FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Files & Folders", "文件与文件夹"),
                            &pal,
                        ))
                        .child(bubble_menu_row(
                            "assets-imp-managed",
                            Some(
                                Icon::new(LucideIcon::Upload)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(
                                locale,
                                "Import files (managed copy)",
                                "导入文件（托管副本）",
                            ),
                            None,
                            None,
                            false,
                            None,
                            &pal,
                            move |window, cx| {
                                p1.update(cx, |p, cx| p.dismiss(window, cx));
                                spawn_file_import_picker(
                                    st_copy.clone(),
                                    StorageMode::ManagedBlob,
                                    locale,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "assets-imp-extref",
                            Some(
                                Icon::new(LucideIcon::Link)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(
                                locale,
                                "Link original files (no copy)",
                                "引用原文件（不复制）",
                            ),
                            None,
                            None,
                            false,
                            None,
                            &pal,
                            move |window, cx| {
                                p2.update(cx, |p, cx| p.dismiss(window, cx));
                                spawn_file_import_picker(
                                    st_ref.clone(),
                                    StorageMode::ExternalRef,
                                    locale,
                                    cx,
                                );
                            },
                        ))
                        .child(bubble_menu_row(
                            "assets-imp-folder",
                            Some(
                                Icon::new(LucideIcon::FolderOpen)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(locale, "Import folder recursively…", "批量导入文件夹…"),
                            None,
                            None,
                            false,
                            None,
                            &pal,
                            move |window, cx| {
                                p3.update(cx, |p, cx| p.dismiss(window, cx));
                                spawn_folder_import_picker(st_dir.clone(), locale, cx);
                            },
                        ))
                        .child(bubble_divider(&pal))
                        .child(bubble_section_heading(
                            tr(locale, "Structured Data & Clipboard", "结构化数据与剪贴板"),
                            &pal,
                        ))
                        .child(bubble_menu_row(
                            "assets-imp-structured",
                            Some(
                                Icon::new(LucideIcon::Database)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.accent)
                                    .into_any_element(),
                            ),
                            tr(
                                locale,
                                "Import CSV / JSON / JSONL table…",
                                "导入 CSV / JSON / JSONL 数据表…",
                            ),
                            None,
                            None,
                            false,
                            None,
                            &pal,
                            move |window, cx| {
                                p4.update(cx, |p, cx| p.dismiss(window, cx));
                                st_wiz.update(cx, |s, cx| {
                                    s.store.open_structured_import_wizard(None);
                                    cx.notify();
                                });
                            },
                        ))
                        .child(bubble_menu_row(
                            "assets-imp-paste",
                            Some(
                                Icon::new(LucideIcon::Clipboard)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.text_secondary)
                                    .into_any_element(),
                            ),
                            tr(
                                locale,
                                "Paste from clipboard",
                                "粘贴剪贴板（截图/文件/文本）",
                            ),
                            Some("Ctrl+V".into()),
                            None,
                            false,
                            None,
                            &pal,
                            move |window, cx| {
                                p5.update(cx, |p, cx| p.dismiss(window, cx));
                                trigger_assets_clipboard_paste(&st_paste, cx);
                            },
                        )),
                    &pal,
                ),
                "anim-assets-import-menu",
                Placement::Bottom,
            )
        })
}

fn view_switcher(
    app_state: &Entity<AppState>,
    mode: AssetViewMode,
    locale: Locale,
    pal: &DesktopPalette,
) -> impl IntoElement {
    let options = [
        (
            AssetViewMode::Card,
            "assets-view-card",
            LucideIcon::LayoutGrid,
        ),
        (AssetViewMode::List, "assets-view-list", LucideIcon::List),
        (
            AssetViewMode::Table,
            "assets-view-table",
            LucideIcon::Database,
        ),
        (
            AssetViewMode::Graph,
            "assets-view-graph",
            LucideIcon::GitFork,
        ),
    ];
    h_flex()
        .id("assets-view-toggle")
        .flex_shrink_0()
        .items_center()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(pal.controls.radius_lg)
        .bg(pal.bg_row_hover)
        .children(options.into_iter().map(|(option, id, icon)| {
            let state = app_state.clone();
            let label = option.label_for(locale);
            let active = mode == option;
            icon_button(id, icon, ControlSize::Default, pal)
                .accessibility_label(label)
                .tooltip(label)
                .aria_selected(active)
                .when(active, |btn| {
                    btn.bg(pal.segmented_active_bg())
                        .border_1()
                        .border_color(pal.segmented_active_border())
                        .text_color(pal.text_primary)
                })
                .when(!active, |btn| btn.text_color(pal.text_secondary))
                .on_click(move |_, _, cx| {
                    state.update(cx, |s, cx| {
                        s.store.set_assets_view_mode(option);
                        cx.notify();
                    })
                })
        }))
        .test_support()
}

fn title_row(app_state: &Entity<AppState>, pal: &DesktopPalette, cx: &App) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets = &store.assets;
    let (title, context) = match assets.scope_filter {
        AssetScopeFilter::All => (tr(locale, "All assets", "全部资产"), None),
        AssetScopeFilter::Scoped(AssetScope::Global) => {
            (tr(locale, "Global assets", "全局资产"), None)
        }
        AssetScopeFilter::Scoped(AssetScope::Project) => (
            tr(locale, "Project assets", "项目资产"),
            store.active_project().map(|p| p.name.clone()),
        ),
        AssetScopeFilter::Scoped(AssetScope::Session) => (
            tr(locale, "Session assets", "会话资产"),
            store
                .active_thread()
                .map(|t| t.display_title(locale).to_owned()),
        ),
    };
    let disabled = store
        .resolved_asset_dir(store.default_write_asset_scope())
        .is_none();
    let refresh = app_state.clone();
    let new = app_state.clone();
    let refresh_label = tr(locale, "Refresh", "刷新");
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .id("assets-collection-title")
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(pal.fonts.lg)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(pal.fonts.sm)
                        .text_color(pal.text_muted)
                        .child(assets.total_matching.to_string()),
                )
                .when_some(context, |row, name| {
                    row.child(div().w(px(1.0)).h(pal.controls.icon_sm).bg(pal.border))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_secondary)
                                .child(name),
                        )
                })
                .test_support(),
        )
        .child(
            icon_button(
                "assets-refresh-btn",
                LucideIcon::RefreshCw,
                ControlSize::Compact,
                pal,
            )
            .accessibility_label(refresh_label)
            .tooltip(refresh_label)
            .on_click(move |_, _, cx| {
                refresh.update(cx, |s, cx| {
                    s.store.refresh_assets_snapshot();
                    cx.notify();
                })
            }),
        )
        .child(
            action_button(
                "assets-new-btn",
                tr(locale, "New", "新建"),
                ControlTone::Secondary,
                ControlSize::Default,
                pal,
            )
            .icon(Icon::new(LucideIcon::Plus))
            .disabled(disabled)
            .on_click(move |_, _, cx| {
                new.update(cx, |s, cx| {
                    s.store.open_create_asset_modal();
                    cx.notify();
                })
            }),
        )
        .child(import_menu(app_state, locale, disabled, pal))
}

pub(super) fn render(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    pal: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets_state = &store.assets;
    let has_query = !assets_state.search_query.trim().is_empty();
    let has_active_filters = assets_state.kind_filter.is_some()
        || assets_state.entity_subtype_filter.is_some()
        || assets_state.tag_filter.is_some()
        || !assets_state.attr_filters.is_empty()
        || assets_state.only_secret
        || assets_state.include_archived;
    let compact = collection_width(store, window) < 780.0 || store.config.font_size_ui >= 19.0;
    let rail = app_state.clone();
    let reset = app_state.clone();
    let multi = app_state.clone();
    let rail_label = if assets_state.left_rail_open {
        tr(locale, "Hide filters", "收起筛选栏")
    } else {
        tr(locale, "Show filters", "展开筛选栏")
    };
    let select_label = if assets_state.multi_select_mode {
        tr(locale, "Done", "完成")
    } else {
        tr(locale, "Select", "多选")
    };
    let reset_label = if has_active_filters {
        tr(locale, "Reset search and filters", "重置搜索和筛选")
    } else {
        tr(locale, "Clear search", "清空搜索")
    };
    let tools = h_flex()
        .id("assets-collection-tools")
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(
            icon_button(
                "assets-rail-toggle",
                LucideIcon::SlidersHorizontal,
                ControlSize::Default,
                pal,
            )
            .aria_selected(assets_state.left_rail_open)
            .accessibility_label(rail_label)
            .tooltip(rail_label)
            .on_click(move |_, _, cx| {
                rail.update(cx, |s, cx| {
                    s.store.assets.left_rail_open = !s.store.assets.left_rail_open;
                    cx.notify();
                })
            }),
        )
        .child(
            div()
                .id("assets-search-input")
                .w(px(540.0))
                .min_w_0()
                .child(with_input_edit_context_menu(
                    Input::new(search_input)
                        .prefix(
                            Icon::new(LucideIcon::Search)
                                .size(pal.controls.icon_sm)
                                .text_color(pal.text_muted),
                        )
                        // With other filters present, allow clearing just the query as well.
                        .cleanable(has_active_filters),
                    search_input,
                    app_state,
                ))
                .test_support(),
        )
        .when(has_query || has_active_filters, |row| {
            row.child(
                icon_button(
                    "assets-reset-filters",
                    if has_active_filters {
                        LucideIcon::RotateCcw
                    } else {
                        LucideIcon::X
                    },
                    ControlSize::Compact,
                    pal,
                )
                .tooltip(reset_label)
                .accessibility_label(reset_label)
                .on_click(move |_, _, cx| {
                    reset.update(cx, |s, cx| {
                        s.store.reset_all_assets_filters();
                        cx.notify();
                    })
                }),
            )
        })
        .child(div().flex_1())
        .child(sort_menu(
            app_state,
            assets_state.sort_order,
            locale,
            compact,
            pal,
        ))
        .when(assets_state.view_mode != AssetViewMode::Graph, |row| {
            row.child(
                action_button(
                    "assets-multiselect-toggle",
                    select_label,
                    if assets_state.multi_select_mode {
                        ControlTone::Secondary
                    } else {
                        ControlTone::Ghost
                    },
                    ControlSize::Compact,
                    pal,
                )
                .icon(Icon::new(LucideIcon::Check))
                .aria_selected(assets_state.multi_select_mode)
                .on_click(move |_, _, cx| {
                    multi.update(cx, |s, cx| {
                        s.store.assets.multi_select_mode = !s.store.assets.multi_select_mode;
                        if !s.store.assets.multi_select_mode {
                            s.store.clear_asset_multi_selection();
                        }
                        cx.notify();
                    })
                }),
            )
        })
        .child(view_switcher(
            app_state,
            assets_state.view_mode,
            locale,
            pal,
        ))
        .test_support();
    v_flex()
        .w_full()
        .flex_shrink_0()
        .px(px(COLLECTION_INSET))
        .pt_4()
        .pb_3()
        .gap_3()
        .child(title_row(app_state, pal, cx))
        .child(tools)
        .into_any_element()
}
