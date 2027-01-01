//! Pure-Rust GPUI native 3-column Asset Space Explorer (`PrimaryMode::Assets`).
//!
//! Zero WebView/HTML: combines a collapsible internal left facet & M16 linkage rail, a compact
//! single-row toolbar (search, sort, Card/List/Table/Graph switcher, explicit multi-select,
//! unified Editor Modal trigger, and Import menu), a dynamic multi-column Table view over
//! `attrs_json`, differentiated media/entity cards, root-entity N-hop subgraph focusing, and a
//! pinned rich preview Detail Drawer.

mod detail_drawer;
mod editor_modal;
mod graph_view;
mod import_wizard_modal;
mod left_rail;
mod link_form;
mod list_and_cards;
mod table_view;

pub use editor_modal::render_asset_editor_modal;
pub use import_wizard_modal::render_structured_import_modal;

use gpui_kit::{ClipboardEntry, ExternalPaths, FontWeight, Hsla, ImageFormat, PathPromptOptions};
use qioqio_assets::{AssetKind, AssetScope, AssetSortOrder, Sensitivity, StorageMode};

use super::*;
use crate::state::app_state::assets::PendingLargeAssetImport;
use crate::state::{AssetScopeFilter, AssetViewMode};
use crate::ui::composer::attachments::format_file_size;
use crate::ui::controls::{
    ControlSize, ControlTone, FLOATING_BUBBLE_PADDING, action_button, bubble_divider,
    bubble_menu_row, bubble_section_heading, icon_button, style_floating_bubble,
};
use crate::ui::motion;

pub(super) fn kind_icon(kind: AssetKind) -> LucideIcon {
    match kind {
        AssetKind::Image => LucideIcon::Image,
        AssetKind::Document => LucideIcon::FileText,
        AssetKind::Entity => LucideIcon::Database,
        AssetKind::Snippet => LucideIcon::Code,
        AssetKind::Note => LucideIcon::StickyNote,
        AssetKind::File => LucideIcon::File,
    }
}

pub(super) fn kind_label(kind: AssetKind, locale: Locale) -> &'static str {
    match kind {
        AssetKind::File => tr(locale, "File", "文件"),
        AssetKind::Image => tr(locale, "Image", "图片"),
        AssetKind::Document => tr(locale, "Document", "文档"),
        AssetKind::Entity => tr(locale, "Entity", "实体"),
        AssetKind::Snippet => tr(locale, "Snippet", "片段"),
        AssetKind::Note => tr(locale, "Note", "笔记"),
    }
}

pub(super) fn scope_label(scope: AssetScope, locale: Locale) -> &'static str {
    match scope {
        AssetScope::Global => tr(locale, "Global", "全局"),
        AssetScope::Project => tr(locale, "Project", "项目"),
        AssetScope::Session => tr(locale, "Session", "会话"),
    }
}

pub(super) fn storage_mode_label(mode: StorageMode, locale: Locale) -> &'static str {
    match mode {
        StorageMode::ManagedBlob => tr(locale, "Managed copy", "托管副本"),
        StorageMode::ExternalRef => tr(locale, "External Ref", "外部引用"),
        StorageMode::Inline => tr(locale, "Inline", "内联文本"),
    }
}

fn sort_label(sort: AssetSortOrder, locale: Locale) -> &'static str {
    match sort {
        AssetSortOrder::UpdatedDesc => tr(locale, "Recently Updated", "最近更新"),
        AssetSortOrder::TitleAsc => tr(locale, "Name A–Z", "名称 A–Z"),
        AssetSortOrder::SizeDesc => tr(locale, "Largest First", "大小降序"),
        AssetSortOrder::KindAsc => tr(locale, "By Type", "按类型"),
    }
}

pub(super) fn badge_pill(text: &str, fg: Hsla, bg: Hsla, pal: &DesktopPalette) -> AnyElement {
    div()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .bg(bg)
        .font_family(pal.mono_font_family)
        .text_size(pal.fonts.micro)
        .text_color(fg)
        .child(text.to_owned())
        .into_any_element()
}

/// Reads the OS clipboard (image, file paths, or plain text) and ingests it directly into Assets.
pub fn trigger_assets_clipboard_paste(app_state: &Entity<AppState>, cx: &mut App) {
    let Some(item) = cx.read_from_clipboard() else {
        app_state.update(cx, |s, cx| {
            let loc = s.store.active_locale();
            s.store.push_toast(
                ToastLevel::Info,
                tr(loc, "Clipboard is empty", "剪贴板为空"),
                None,
            );
            cx.notify();
        });
        return;
    };

    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                let (ext, mime) = match image.format {
                    ImageFormat::Png => ("png", "image/png"),
                    ImageFormat::Jpeg => ("jpg", "image/jpeg"),
                    ImageFormat::Webp => ("webp", "image/webp"),
                    ImageFormat::Gif => ("gif", "image/gif"),
                    ImageFormat::Bmp => ("bmp", "image/bmp"),
                    ImageFormat::Tiff => ("tiff", "image/tiff"),
                    ImageFormat::Svg => ("svg", "image/svg+xml"),
                    _ => ("png", "image/png"),
                };
                let bytes = image.bytes.clone();
                app_state.update(cx, |s, cx| {
                    let _ = s.store.import_clipboard_image_bytes(&bytes, ext, mime);
                    cx.notify();
                });
                return;
            }
            ClipboardEntry::ExternalPaths(ext_paths) if !ext_paths.paths().is_empty() => {
                let files: Vec<_> = ext_paths
                    .paths()
                    .iter()
                    .filter(|p| p.is_file())
                    .cloned()
                    .collect();
                if !files.is_empty() {
                    app_state.update(cx, |s, cx| {
                        s.store.import_local_assets_with_large_file_guard(files);
                        cx.notify();
                    });
                    return;
                }
            }
            _ => {}
        }
    }

    if let Some(text) = item.text()
        && !text.trim().is_empty()
    {
        let locale = app_state.read(cx).store.active_locale();
        let first_line: String = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(str::trim)
            .unwrap_or(tr(locale, "Clipboard note", "剪贴板笔记"))
            .chars()
            .take(48)
            .collect();
        let kind = if text.contains('\n') && (text.contains('{') || text.contains("fn ") || text.contains("def ") || text.contains("import ")) {
            AssetKind::Snippet
        } else {
            AssetKind::Note
        };
        app_state.update(cx, |s, cx| {
            s.store
                .open_create_asset_modal_with_prefill(kind, first_line, text);
            cx.notify();
        });
        return;
    }

    app_state.update(cx, |s, cx| {
        let loc = s.store.active_locale();
        s.store.push_toast(
            ToastLevel::Info,
            tr(
                loc,
                "Nothing importable found on clipboard",
                "剪贴板中未检测到可导入的图片、文件或文本",
            ),
            None,
        );
        cx.notify();
    });
}

fn spawn_file_import_picker(
    app_state: Entity<AppState>,
    storage_mode: StorageMode,
    locale: Locale,
    cx: &mut App,
) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(
            match storage_mode {
                StorageMode::ExternalRef => tr(
                    locale,
                    "Select local files to link in place (ExternalRef)",
                    "选择要原地引用的本地文件（不复制副本）",
                ),
                _ => tr(
                    locale,
                    "Select files or images to import as assets",
                    "选择要导入为资产的文件或图片",
                ),
            }
            .into(),
        ),
    });
    let weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await {
            let _ = weak.update(cx, |s, cx| {
                s.store.import_local_assets_with_mode(paths, storage_mode);
                cx.notify();
            });
        }
    })
    .detach();
}

fn spawn_folder_import_picker(app_state: Entity<AppState>, locale: Locale, cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(
            tr(
                locale,
                "Select a folder to batch-import its files into Assets",
                "选择要递归批量导入文件的文件夹",
            )
            .into(),
        ),
    });
    let weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await
            && let Some(dir) = paths.first()
        {
            let dir = dir.clone();
            let _ = weak.update(cx, |s, cx| {
                s.store.import_local_folder(&dir, StorageMode::ManagedBlob);
                cx.notify();
            });
        }
    })
    .detach();
}

pub fn render_assets_explorer_view(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let pal = *palette;
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let assets_state = &store.assets;
    let active_scope_filter = assets_state.scope_filter;
    let active_scope = assets_state.scope;
    let view_mode = assets_state.view_mode;
    let sort_order = assets_state.sort_order;
    let left_rail_open = assets_state.left_rail_open;
    let multi_select_mode = assets_state.multi_select_mode;
    let last_error = assets_state.last_error.clone();
    let has_detail = assets_state.selected_detail.is_some();
    let focus_root_title = assets_state.focus_root_title.clone();
    let focus_max_depth = assets_state.focus_max_depth;
    let active_attr_filters: Vec<(String, String)> = assets_state
        .attr_filters
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let has_active_filters = !assets_state.search_query.trim().is_empty()
        || assets_state.kind_filter.is_some()
        || assets_state.entity_subtype_filter.is_some()
        || assets_state.tag_filter.is_some()
        || !assets_state.attr_filters.is_empty()
        || assets_state.only_secret
        || assets_state.include_archived;
    let multi_selected = if view_mode != AssetViewMode::Graph
        && store.is_asset_multi_select_active()
    {
        store.selected_visible_assets()
    } else {
        Vec::new()
    };
    let total_visible_items = assets_state.items.len();
    let is_dev_showcase = store.is_asset_showcase_active();
    let write_scope = store.default_write_asset_scope();
    let write_scope_unavailable = store.resolved_asset_dir(write_scope).is_none();
    let session_unavailable = active_scope_filter == AssetScopeFilter::Scoped(AssetScope::Session)
        && store.resolved_asset_dir(AssetScope::Session).is_none();

    let view_selected_idx = match view_mode {
        AssetViewMode::Card => 0,
        AssetViewMode::List => 1,
        AssetViewMode::Table => 2,
        AssetViewMode::Graph => 3,
    };

    let st_rail = app_state.clone();
    let st_view = app_state.clone();
    let st_multi = app_state.clone();
    let st_new = app_state.clone();
    let st_refresh = app_state.clone();
    let st_drop = app_state.clone();
    let st_exit_demo = app_state.clone();
    let st_sort = app_state.clone();
    let st_import_menu = app_state.clone();
    let st_focus_clear = app_state.clone();
    let st_reset_filters = app_state.clone();
    let drop_accent = pal.accent;

    let sort_popover = FloatingPopover::new("assets-sort-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(4.0))
        .trigger(
            action_button(
                "assets-sort-btn",
                sort_label(sort_order, locale),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(LucideIcon::ArrowUpDown)),
        )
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
        });

    let import_popover = FloatingPopover::new("assets-import-popover")
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(4.0))
        .trigger(
            action_button(
                "assets-import-btn",
                tr(locale, "Import", "导入"),
                ControlTone::Primary,
                ControlSize::Compact,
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
                            tr(locale, "Import files (managed copy)", "导入文件（托管副本）"),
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
                            tr(locale, "Link original files (no copy)", "引用原文件（不复制）"),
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
                            tr(locale, "Import CSV / JSON / JSONL table…", "导入 CSV / JSON / JSONL 数据表…"),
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
                            tr(locale, "Paste from clipboard", "粘贴剪贴板（截图/文件/文本）"),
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
        });

    v_flex()
        .id("assets-explorer-root")
        .flex_1()
        .w_full()
        .min_w_0()
        .h_full()
        .min_h_0()
        .drag_over::<ExternalPaths>(move |style, _, _, _| {
            style.border_2().border_color(drop_accent.opacity(0.65))
        })
        .on_drop(move |paths: &ExternalPaths, _, cx| {
            let dropped = paths.paths().to_vec();
            if dropped.is_empty() {
                return;
            }
            st_drop.update(cx, |s, cx| {
                let loc = s.store.active_locale();
                let target_scope = s.store.default_write_asset_scope();
                if s.store.resolved_asset_dir(target_scope).is_none() {
                    s.store.push_toast(
                        ToastLevel::Warning,
                        tr(
                            loc,
                            "Select or start a thread first to import into Session assets.",
                            "请先选择或新建一个对话会话，再导入会话级资产。",
                        ),
                        None,
                    );
                    cx.notify();
                    return;
                }
                let dirs: Vec<_> = dropped.iter().filter(|p| p.is_dir()).cloned().collect();
                let files: Vec<_> = dropped.into_iter().filter(|p| p.is_file()).collect();
                for dir in dirs {
                    s.store.import_local_folder(&dir, StorageMode::ManagedBlob);
                }
                if !files.is_empty() {
                    s.store.import_local_assets_with_large_file_guard(files);
                }
                cx.notify();
            });
        })
        // 1. Compact Single-Row Top Toolbar
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .flex_wrap()
                .bg(pal.bg_surface)
                .border_b_1()
                .border_color(pal.border_subtle)
                // Left: Rail toggle + Search
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(220.0))
                        .items_center()
                        .gap_1p5()
                        .child(
                            icon_button(
                                "assets-rail-toggle",
                                LucideIcon::PanelLeft,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(if left_rail_open {
                                tr(locale, "Hide filters sidebar", "收起左侧筛选栏")
                            } else {
                                tr(locale, "Show filters sidebar", "展开左侧筛选栏")
                            })
                            .on_click(move |_, _, cx| {
                                st_rail.update(cx, |s, cx| {
                                    s.store.assets.left_rail_open = !s.store.assets.left_rail_open;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            div()
                                .id("assets-search-input")
                                .flex_1()
                                .min_w(px(160.0))
                                .child(with_input_edit_context_menu(
                                    Input::new(search_input).cleanable(true),
                                    search_input,
                                    app_state,
                                ))
                                .test_support(),
                        )
                        .when(has_active_filters, |row| {
                            row.child(
                                action_button(
                                    "assets-reset-filters",
                                    tr(locale, "Reset", "重置筛选"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::X))
                                .on_click(move |_, _, cx| {
                                    st_reset_filters.update(cx, |s, cx| {
                                        s.store.reset_all_assets_filters();
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
                // Right: Sort, View Switcher (Card|List|Table|Graph), Multi-select, New, Import ▾, Refresh
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_wrap()
                        .child(sort_popover)
                        .child(segmented_control(
                            "assets-view-toggle",
                            vec![
                                SegmentedOption {
                                    id: "assets-view-card".into(),
                                    label: AssetViewMode::Card.label_for(locale).into(),
                                    icon: Some(LucideIcon::LayoutGrid),
                                },
                                SegmentedOption {
                                    id: "assets-view-list".into(),
                                    label: AssetViewMode::List.label_for(locale).into(),
                                    icon: Some(LucideIcon::List),
                                },
                                SegmentedOption {
                                    id: "assets-view-table".into(),
                                    label: AssetViewMode::Table.label_for(locale).into(),
                                    icon: Some(LucideIcon::Database),
                                },
                                SegmentedOption {
                                    id: "assets-view-graph".into(),
                                    label: AssetViewMode::Graph.label_for(locale).into(),
                                    icon: Some(LucideIcon::GitFork),
                                },
                            ],
                            view_selected_idx,
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                let mode = match idx {
                                    0 => AssetViewMode::Card,
                                    1 => AssetViewMode::List,
                                    2 => AssetViewMode::Table,
                                    _ => AssetViewMode::Graph,
                                };
                                st_view.update(cx, |s, cx| {
                                    s.store.set_assets_view_mode(mode);
                                    cx.notify();
                                });
                            },
                        ))
                        .when(view_mode != AssetViewMode::Graph, |row| {
                            row.child(
                                action_button(
                                    "assets-multiselect-toggle",
                                    tr(locale, "Select", "多选"),
                                    if multi_select_mode {
                                        ControlTone::Secondary
                                    } else {
                                        ControlTone::Ghost
                                    },
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Check))
                                .on_click(move |_, _, cx| {
                                    st_multi.update(cx, |s, cx| {
                                        s.store.assets.multi_select_mode =
                                            !s.store.assets.multi_select_mode;
                                        if !s.store.assets.multi_select_mode {
                                            s.store.clear_asset_multi_selection();
                                        }
                                        cx.notify();
                                    });
                                }),
                            )
                        })
                        .child(
                            action_button(
                                "assets-new-btn",
                                tr(locale, "New", "新建"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Plus))
                            .disabled(write_scope_unavailable)
                            .on_click(move |_, _, cx| {
                                st_new.update(cx, |s, cx| {
                                    s.store.open_create_asset_modal();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(import_popover)
                        .child(
                            icon_button(
                                "assets-refresh-btn",
                                LucideIcon::RotateCcw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Refresh", "刷新"))
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.store.refresh_assets_snapshot();
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        // Optional Dev Panel sandbox banner
        .when(is_dev_showcase, |col| {
            col.child(
                h_flex()
                    .id("assets-dev-showcase-banner")
                    .mx_4()
                    .mt_1p5()
                    .px_3()
                    .py_1()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .rounded_md()
                    .bg(pal.accent_soft)
                    .border_1()
                    .border_color(pal.accent.opacity(0.35))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(pal.fonts.xs)
                            .text_color(pal.accent)
                            .child(tr(
                                locale,
                                "Developer Showcase Sandbox (isolated temp DB; your real Global/Project/Session assets are untouched)",
                                "开发者演示沙盒（独立临时库；不会修改你的真实 全局 / 项目 / 会话 资产）",
                            )),
                    )
                    .child(
                        action_button(
                            "assets-exit-demo-banner-btn",
                            tr(locale, "Restore Live Assets", "还原真实资产"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_exit_demo.update(cx, |s, cx| {
                                s.store.clear_asset_showcase_overrides();
                                cx.notify();
                            });
                        }),
                    )
                    .test_support(),
            )
        })
        // Optional active attribute filter chip strip
        .when(!active_attr_filters.is_empty(), |col| {
            col.child(
                h_flex()
                    .id("assets-attr-filter-strip")
                    .mx_3()
                    .mt_1p5()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .children(active_attr_filters.into_iter().map(|(k, v)| {
                        let k_rm = k.clone();
                        let st_rm = app_state.clone();
                        h_flex()
                            .id(ElementId::Name(format!("assets-attr-chip-{k}").into()))
                            .px_2()
                            .py_0p5()
                            .gap_1()
                            .items_center()
                            .rounded(pal.controls.radius_sm)
                            .bg(pal.accent_soft)
                            .border_1()
                            .border_color(pal.accent.opacity(0.35))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let key = k_rm.clone();
                                st_rm.update(cx, |s, cx| {
                                    s.store.remove_assets_attr_filter(&key);
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.accent)
                                    .child(format!("attr:{k}={v}")),
                            )
                            .child(
                                Icon::new(LucideIcon::X)
                                    .size(pal.icon(10.0))
                                    .text_color(pal.accent),
                            )
                            .test_support()
                    }))
                    .test_support(),
            )
        })
        // Optional Root-Entity Subgraph Focus Banner (applies across Table, List, Card, AND Graph!)
        .when_some(focus_root_title, |col, root_title| {
            col.child(
                h_flex()
                    .id("assets-focus-banner")
                    .mx_3()
                    .mt_2()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .rounded_lg()
                    .bg(pal.accent_soft)
                    .border_1()
                    .border_color(pal.accent.opacity(0.45))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Icon::new(LucideIcon::GitFork)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.accent),
                            )
                            .child(
                                div()
                                    .text_size(pal.fonts.xs)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_primary)
                                    .child(match locale {
                                        Locale::ZhCn => format!("子图聚焦：{root_title}"),
                                        Locale::EnUs => format!("Subgraph Focus: {root_title}"),
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_0p5()
                                    .children((1usize..=6).map(|d| {
                                        let st_d = app_state.clone();
                                        action_button(
                                            ElementId::Name(format!("assets-focus-depth-{d}").into()),
                                            match locale {
                                                Locale::ZhCn => format!("{d}跳"),
                                                Locale::EnUs => format!("{d}h"),
                                            },
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .selected(focus_max_depth == d)
                                        .on_click(move |_, _, cx| {
                                            st_d.update(cx, |s, cx| {
                                                s.store.set_assets_focus_max_depth(d);
                                                cx.notify();
                                            });
                                        })
                                    })),
                            ),
                    )
                    .child(
                        action_button(
                            "assets-focus-clear-btn",
                            tr(locale, "Clear Focus", "退出子图聚焦"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_focus_clear.update(cx, |s, cx| {
                                s.store.clear_assets_focus_root();
                                cx.notify();
                            });
                        }),
                    )
                    .test_support(),
            )
        })
        // Optional subtle notice when Session scope has no active thread directory
        .when(session_unavailable, |col| {
            col.child(
                div()
                    .mx_4()
                    .mt_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(pal.warning_soft)
                    .border_1()
                    .border_color(pal.warning.opacity(0.35))
                    .text_size(pal.fonts.xs)
                    .text_color(pal.warning)
                    .child(tr(
                        locale,
                        "Select or start a thread first to use Session-scoped assets.",
                        "请先选择或新建一个对话会话，再使用会话级资产空间。",
                    )),
            )
        })
        // Optional error banner
        .when_some(last_error, |col, err| {
            col.child(
                div()
                    .mx_4()
                    .mt_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(pal.danger_soft)
                    .border_1()
                    .border_color(pal.danger.opacity(0.35))
                    .text_size(pal.fonts.xs)
                    .text_color(pal.danger)
                    .child(err),
            )
        })
        // Multi-selection bulk action bar
        .when(multi_selected.len() > 1, |col| {
            let count = multi_selected.len();
            let ids: Vec<String> = multi_selected.iter().map(|r| r.id.clone()).collect();
            let promotable_count = multi_selected
                .iter()
                .filter(|r| r.sensitivity != Sensitivity::Secret)
                .count();
            let same_scope = multi_selected
                .first()
                .map(|f| f.scope)
                .filter(|&sc| multi_selected.iter().all(|r| r.scope == sc));
            let target_promote_scope = same_scope.and_then(|sc| match sc {
                AssetScope::Session => Some(AssetScope::Project),
                AssetScope::Project => Some(AssetScope::Global),
                AssetScope::Global => None,
            });
            let st_sel_all = app_state.clone();
            let st_clear = app_state.clone();
            let st_bulk_insert = app_state.clone();
            let st_bulk_promote = app_state.clone();
            let st_bulk_delete = app_state.clone();
            let ids_insert = ids.clone();
            let ids_promote = ids.clone();
            let ids_delete = ids;
            let count_label = match locale {
                Locale::ZhCn => format!("已选 {count} 项"),
                Locale::EnUs => format!("{count} selected"),
            };
            let all_ext_ref = multi_selected
                .iter()
                .all(|r| r.storage_mode == StorageMode::ExternalRef);
            let delete_label = match (locale, all_ext_ref) {
                (Locale::ZhCn, true) => format!("移除引用 ({count})"),
                (Locale::ZhCn, false) => format!("删除 ({count})"),
                (Locale::EnUs, true) => format!("Remove links ({count})"),
                (Locale::EnUs, false) => format!("Delete ({count})"),
            };
            let promote_label = match (locale, target_promote_scope) {
                (Locale::ZhCn, Some(AssetScope::Project)) => "提升至项目",
                (Locale::ZhCn, Some(AssetScope::Global)) => "提升至全局",
                (Locale::EnUs, Some(AssetScope::Project)) => "Promote to project",
                (Locale::EnUs, Some(AssetScope::Global)) => "Promote to global",
                _ => tr(locale, "Promote", "提升"),
            };
            col.child(
                h_flex()
                    .id("assets-bulk-action-bar")
                    .mx_3()
                    .mt_2()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .rounded_lg()
                    .bg(pal.accent_soft)
                    .border_1()
                    .border_color(pal.accent.opacity(0.45))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Icon::new(LucideIcon::Check)
                                    .size(pal.icon(13.5))
                                    .text_color(pal.accent),
                            )
                            .child(
                                div()
                                    .text_size(pal.fonts.xs)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text_primary)
                                    .child(count_label),
                            )
                            .when(count < total_visible_items, |row| {
                                row.child(
                                    action_button(
                                        "assets-bulk-select-all",
                                        tr(locale, "Select all", "全选"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_sel_all.update(cx, |s, cx| {
                                            s.store.select_all_visible_assets();
                                            cx.notify();
                                        });
                                    }),
                                )
                            })
                            .child(
                                action_button(
                                    "assets-bulk-clear",
                                    tr(locale, "Clear", "取消选择"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_clear.update(cx, |s, cx| {
                                        s.store.clear_asset_multi_selection();
                                        s.store.assets.multi_select_mode = false;
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                action_button(
                                    "assets-bulk-insert-chat",
                                    tr(locale, "Reference in chat", "引用到对话"),
                                    ControlTone::Primary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::MessageSquare))
                                .on_click(move |_, _, cx| {
                                    let ids = ids_insert.clone();
                                    st_bulk_insert.update(cx, |s, cx| {
                                        s.store.insert_assets_into_chat_batch(&ids);
                                        cx.notify();
                                    });
                                }),
                            )
                            .when_some(target_promote_scope, |row, target_scope| {
                                let src_sc = same_scope.unwrap_or(active_scope);
                                let disabled = promotable_count == 0;
                                row.child(
                                    action_button(
                                        "assets-bulk-promote",
                                        promote_label,
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(if disabled {
                                        LucideIcon::Lock
                                    } else {
                                        LucideIcon::ArrowUp
                                    }))
                                    .disabled(disabled)
                                    .when(!disabled, |btn| {
                                        btn.on_click(move |_, _, cx| {
                                            let ids = ids_promote.clone();
                                            st_bulk_promote.update(cx, |s, cx| {
                                                let _ = s.store.promote_assets_batch(
                                                    src_sc,
                                                    &ids,
                                                    target_scope,
                                                );
                                                cx.notify();
                                            });
                                        })
                                    }),
                                )
                            })
                            .child(
                                action_button(
                                    "assets-bulk-delete",
                                    delete_label,
                                    ControlTone::Danger,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::Trash))
                                .on_click(move |_, _, cx| {
                                    let ids = ids_delete.clone();
                                    st_bulk_delete.update(cx, |s, cx| {
                                        if let Some(target) =
                                            s.store.build_assets_delete_confirm_target(&ids)
                                        {
                                            s.store.delete_confirm_modal = Some(target);
                                            cx.notify();
                                        }
                                    });
                                }),
                            ),
                    )
                    .test_support(),
            )
        })
        // 2. Main 3-Column Body (Collapsible Left Rail | Center Content | Right Detail Drawer)
        .child(
            h_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .when(left_rail_open, |row| {
                    row.child(left_rail::render_assets_left_rail(app_state, palette, cx))
                })
                .child(match view_mode {
                    AssetViewMode::Graph => {
                        graph_view::render_assets_graph_view(app_state, palette, window, cx)
                    }
                    AssetViewMode::Table => {
                        table_view::render_assets_table_view(app_state, palette, cx)
                    }
                    AssetViewMode::Card | AssetViewMode::List => {
                        list_and_cards::render_assets_collection(app_state, palette, window, cx)
                    }
                })
                .when(has_detail, |row| {
                    row.child(detail_drawer::render_asset_detail_drawer(
                        app_state,
                        palette,
                        window,
                        cx,
                    ))
                }),
        )
        .test_support()
        .into_any_element()
}

pub fn render_large_asset_import_modal(
    app_state: &Entity<AppState>,
    pending: &PendingLargeAssetImport,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let pal = *palette;
    let locale = app_state.read(cx).store.active_locale();
    let count = pending.files.len();
    let title_subject = if count == 1 {
        pending.files[0]
            .0
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned()
    } else {
        match locale {
            Locale::ZhCn => format!("{count} 个文件"),
            Locale::EnUs => format!("{count} files"),
        }
    };
    let heading = match locale {
        Locale::ZhCn => format!("大文件导入方式 · {title_subject}"),
        Locale::EnUs => format!("Large file import · {title_subject}"),
    };
    let desc = tr(
        locale,
        "Files over 10 MB can be linked in place to save disk space, or copied into Asset Space.",
        "以下文件超过 10 MB：建议选择「引用原文件」以节省磁盘空间，也可以选择「保存副本」复制到资产库。",
    );

    let st_bg = app_state.clone();
    let st_cancel = app_state.clone();
    let st_copy = app_state.clone();
    let st_ref = app_state.clone();

    motion::animate_modal_backdrop(
        crate::ui::controls::clip_to_window_corners(
            div()
                .id("assets-large-import-backdrop")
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
            .on_mouse_down(gpui_kit::MouseButton::Left, move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.cancel_pending_large_asset_import();
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("assets-large-import-modal")
                    .w(px(460.0))
                    .max_w(gpui_kit::relative(0.92))
                    .max_h(gpui_kit::relative(0.90))
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        v_flex()
                            .p_5()
                            .gap_2p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(LucideIcon::Upload)
                                            .size(pal.icon(16.0))
                                            .text_color(pal.accent),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(pal.fonts.lg)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_primary)
                                            .child(heading),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(pal.fonts.xs)
                                    .text_color(pal.text_muted)
                                    .child(desc),
                            )
                            .child(
                                v_flex()
                                    .w_full()
                                    .max_h(px(160.0))
                                    .p_2()
                                    .gap_1()
                                    .rounded_md()
                                    .bg(pal.bg_canvas)
                                    .border_1()
                                    .border_color(pal.border_subtle)
                                    .children(pending.files.iter().take(5).map(|(path, size)| {
                                        let name = path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("file")
                                            .to_owned();
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(pal.fonts.xs)
                                                    .text_color(pal.text_primary)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(pal.mono_font_family)
                                                    .text_size(pal.fonts.micro)
                                                    .text_color(pal.text_muted)
                                                    .child(format_file_size(*size)),
                                            )
                                    }))
                                    .when(count > 5, |col| {
                                        let extra = count - 5;
                                        col.child(
                                            div()
                                                .text_size(pal.fonts.micro)
                                                .text_color(pal.text_muted)
                                                .child(match locale {
                                                    Locale::ZhCn => format!("以及另外 {extra} 个文件"),
                                                    Locale::EnUs => format!("and {extra} more file(s)"),
                                                }),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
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
                                    "assets-large-import-cancel",
                                    tr(locale, "Cancel", "取消"),
                                    ControlTone::Ghost,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.cancel_pending_large_asset_import();
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "assets-large-import-copy",
                                    tr(locale, "Copy to library", "保存副本"),
                                    ControlTone::Secondary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_copy.update(cx, |s, cx| {
                                        s.store.resolve_pending_large_asset_import(
                                            StorageMode::ManagedBlob,
                                        );
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "assets-large-import-ref",
                                    tr(locale, "Link original", "引用原文件"),
                                    ControlTone::Primary,
                                    ControlSize::Default,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_ref.update(cx, |s, cx| {
                                        s.store.resolve_pending_large_asset_import(
                                            StorageMode::ExternalRef,
                                        );
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .test_support(),
                "anim-assets-large-import-modal",
            )),
        "anim-assets-large-import-backdrop",
    )
}
