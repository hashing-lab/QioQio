//! Pure-Rust GPUI native 3-layer Asset Space Explorer (`PrimaryMode::Assets`).
//!
//! Zero WebView/HTML: reads live local `Global`, `Project`, and `Session` `assets.db`
//! SQLite WAL + FTS5 stores directly via `qioqio-assets`, supports Card/List dual view,
//! native image/Markdown/attrs/link preview, drag-and-drop & file dialog import
//! (`ManagedBlob` copy or `ExternalRef` link), Composer chip insertion, and a strict
//! UI + Rust-enforced promotion gate blocking `Sensitivity::Secret` assets.

mod detail_drawer;
mod list_and_cards;

use gpui_kit::{ExternalPaths, Hsla, PathPromptOptions};
use qioqio_assets::{AssetKind, AssetScope, Sensitivity, StorageMode};

use super::*;
use crate::state::AssetViewMode;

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
        StorageMode::ManagedBlob => tr(locale, "Managed Blob", "托管 Blob"),
        StorageMode::ExternalRef => tr(locale, "External Ref", "外部引用"),
        StorageMode::Inline => tr(locale, "Inline", "内联文本"),
    }
}

pub(super) fn badge_pill(text: &str, fg: Hsla, bg: Hsla, pal: &DesktopPalette) -> AnyElement {
    div()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.28))
        .font_family(pal.mono_font_family)
        .text_size(pal.fonts.micro)
        .text_color(fg)
        .child(text.to_owned())
        .into_any_element()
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
    let active_scope = assets_state.scope;
    let kind_filter = assets_state.kind_filter;
    let view_mode = assets_state.view_mode;
    let last_error = assets_state.last_error.clone();
    let has_detail = assets_state.selected_detail.is_some();
    let item_count = assets_state.items.len();
    let scope_dir_disp = store
        .resolved_asset_dir(active_scope)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| tr(locale, "Unavailable for current thread/project", "当前会话或项目不可用").to_owned());

    // Remember user's chosen import mode (`ManagedBlob` copy vs `ExternalRef` link) across redraws.
    let import_mode_state = window.use_keyed_state("assets-import-storage-mode", cx, |_, _| false);
    let use_external_ref = *import_mode_state.read(cx);
    let import_storage_mode = if use_external_ref {
        StorageMode::ExternalRef
    } else {
        StorageMode::ManagedBlob
    };

    let scope_selected_idx = match active_scope {
        AssetScope::Global => 0,
        AssetScope::Project => 1,
        AssetScope::Session => 2,
    };
    let view_selected_idx = match view_mode {
        AssetViewMode::Card => 0,
        AssetViewMode::List => 1,
    };

    let st_back = app_state.clone();
    let st_scope = app_state.clone();
    let st_view = app_state.clone();
    let st_refresh = app_state.clone();
    let st_import = app_state.clone();
    let st_drop = app_state.clone();
    let st_reset = app_state.clone();
    let search_for_reset = search_input.clone();
    let drop_accent = pal.accent;
    let import_mode_toggle_state = import_mode_state.clone();

    let kind_pills: [(Option<AssetKind>, &'static str, &'static str); 7] = [
        (None, "assets-kind-all", tr(locale, "All", "全部")),
        (Some(AssetKind::Image), "assets-kind-image", kind_label(AssetKind::Image, locale)),
        (Some(AssetKind::Document), "assets-kind-document", kind_label(AssetKind::Document, locale)),
        (Some(AssetKind::Entity), "assets-kind-entity", kind_label(AssetKind::Entity, locale)),
        (Some(AssetKind::Snippet), "assets-kind-snippet", kind_label(AssetKind::Snippet, locale)),
        (Some(AssetKind::Note), "assets-kind-note", kind_label(AssetKind::Note, locale)),
        (Some(AssetKind::File), "assets-kind-file", kind_label(AssetKind::File, locale)),
    ];

    v_flex()
        .id("assets-explorer-root")
        .flex_1()
        .w_full()
        .min_w_0()
        .h_full()
        .min_h_0()
        .bg(pal.bg_canvas)
        .drag_over::<ExternalPaths>(move |style, _, _, _| {
            style.border_2().border_color(drop_accent.opacity(0.65))
        })
        .on_drop(move |paths: &ExternalPaths, _, cx| {
            let dropped = paths.paths().to_vec();
            if dropped.is_empty() {
                return;
            }
            st_drop.update(cx, |s, cx| {
                for path in dropped {
                    if path.is_file() {
                        let _ = s.store.import_local_asset(
                            &path,
                            import_storage_mode,
                            Sensitivity::Normal,
                        );
                    }
                }
                cx.notify();
            });
        })
        // 1. Top Bar (Navigation, Scope Switcher, Kind Filters, Search, View Toggle, Import)
        .child(
            v_flex()
                .w_full()
                .px_5()
                .py_3()
                .gap_2p5()
                .bg(pal.bg_surface)
                .border_b_1()
                .border_color(pal.border_subtle)
                // Row 1: Back + Title + Scope Segmented Switcher + View Toggle + Import
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    action_button(
                                        "assets-nav-back",
                                        tr(locale, "Back", "返回"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::ArrowLeft))
                                    .on_click(move |_, _, cx| {
                                        st_back.update(cx, |s, cx| {
                                            s.store.close_assets_explorer();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    Icon::new(LucideIcon::Layers)
                                        .size(pal.icon(16.0))
                                        .text_color(pal.accent),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(pal.text_primary)
                                        .child(tr(locale, "Assets", "资产")),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(pal.bg_code_inline)
                                        .font_family(pal.mono_font_family)
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_muted)
                                        .child(format!("{item_count}")),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .child(segmented_control(
                                    "assets-scope-switcher",
                                    vec![
                                        SegmentedOption {
                                            id: "assets-scope-global".into(),
                                            label: scope_label(AssetScope::Global, locale).into(),
                                            icon: Some(LucideIcon::Globe),
                                        },
                                        SegmentedOption {
                                            id: "assets-scope-project".into(),
                                            label: scope_label(AssetScope::Project, locale).into(),
                                            icon: Some(LucideIcon::Folder),
                                        },
                                        SegmentedOption {
                                            id: "assets-scope-session".into(),
                                            label: scope_label(AssetScope::Session, locale).into(),
                                            icon: Some(LucideIcon::MessageSquare),
                                        },
                                    ],
                                    scope_selected_idx,
                                    ControlSize::Compact,
                                    palette,
                                    move |idx, _, cx| {
                                        let next = match idx {
                                            0 => AssetScope::Global,
                                            1 => AssetScope::Project,
                                            _ => AssetScope::Session,
                                        };
                                        st_scope.update(cx, |s, cx| {
                                            s.store.set_assets_scope(next);
                                            cx.notify();
                                        });
                                    },
                                ))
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
                                    ],
                                    view_selected_idx,
                                    ControlSize::Compact,
                                    palette,
                                    move |idx, _, cx| {
                                        let mode = if idx == 0 {
                                            AssetViewMode::Card
                                        } else {
                                            AssetViewMode::List
                                        };
                                        st_view.update(cx, |s, cx| {
                                            s.store.set_assets_view_mode(mode);
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(
                                    action_button(
                                        "assets-import-mode-toggle",
                                        if use_external_ref {
                                            tr(locale, "Mode: Link Ref", "模式: 外部引用")
                                        } else {
                                            tr(locale, "Mode: Copy Blob", "模式: 复制 Blob")
                                        },
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(tr(
                                        locale,
                                        "Toggle import mode between ManagedBlob copy and ExternalRef link",
                                        "切换导入模式：托管 Blob 复制或外部路径引用",
                                    ))
                                    .on_click(move |_, _, cx| {
                                        import_mode_toggle_state.update(cx, |flag, cx| {
                                            *flag = !*flag;
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "assets-import-btn",
                                        tr(locale, "Import File", "导入文件"),
                                        ControlTone::Primary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Upload))
                                    .tooltip(tr(
                                        locale,
                                        "Import local files or images into the active scope (or drag & drop anywhere here)",
                                        "导入本地文件或图片到当前作用域（也支持直接拖入页面）",
                                    ))
                                    .on_click(move |_, _, cx| {
                                        let rx = cx.prompt_for_paths(PathPromptOptions {
                                            files: true,
                                            directories: false,
                                            multiple: true,
                                            prompt: Some(
                                                tr(
                                                    locale,
                                                    "Select files or images to import as assets",
                                                    "选择要导入为资产的文件或图片",
                                                )
                                                .into(),
                                            ),
                                        });
                                        let weak = st_import.downgrade();
                                        cx.spawn(async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await {
                                                let _ = weak.update(cx, |s, cx| {
                                                    for path in paths {
                                                        if path.is_file() {
                                                            let _ = s.store.import_local_asset(
                                                                &path,
                                                                import_storage_mode,
                                                                Sensitivity::Normal,
                                                            );
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    }),
                                )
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
                // Row 2: Live FTS5 search input + Kind filter pills
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .id("assets-search-input")
                                .flex_1()
                                .min_w(px(220.0))
                                .child(with_input_edit_context_menu(
                                    Input::new(search_input).cleanable(true),
                                    search_input,
                                    app_state,
                                ))
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .flex_wrap()
                                .children(kind_pills.into_iter().map(|(kind_opt, id, label)| {
                                    let is_active = kind_filter == kind_opt;
                                    let st_kind = app_state.clone();
                                    action_button(
                                        id,
                                        label,
                                        if is_active {
                                            ControlTone::Primary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .when_some(kind_opt, |btn, k| btn.icon(Icon::new(kind_icon(k))))
                                    .on_click(move |_, _, cx| {
                                        st_kind.update(cx, |s, cx| {
                                            s.store.set_assets_kind_filter(kind_opt);
                                            cx.notify();
                                        });
                                    })
                                })),
                        )
                        .child(
                            action_button(
                                "assets-reset-filters",
                                tr(locale, "Reset", "重置"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                search_for_reset.update(cx, |i, cx| i.set_value("", window, cx));
                                st_reset.update(cx, |s, cx| {
                                    s.store.set_assets_kind_filter(None);
                                    s.store.set_assets_search_query("");
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Row 3: Active scope directory path strip
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(format!(
                                    "{}: {scope_dir_disp}",
                                    scope_label(active_scope, locale)
                                )),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .child(format!(
                                    "{}: {}",
                                    tr(locale, "Drop import", "拖放导入"),
                                    storage_mode_label(import_storage_mode, locale)
                                )),
                        ),
                ),
        )
        // Optional error banner
        .when_some(last_error, |col, err| {
            col.child(
                div()
                    .mx_5()
                    .mt_3()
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
        // 2. Main Master-Detail Body
        .child(
            h_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(list_and_cards::render_assets_collection(
                    app_state,
                    palette,
                    cx,
                ))
                .when(has_detail, |row| {
                    row.child(detail_drawer::render_asset_detail_drawer(
                        app_state,
                        palette,
                        cx,
                    ))
                }),
        )
        .test_support()
        .into_any_element()
}
