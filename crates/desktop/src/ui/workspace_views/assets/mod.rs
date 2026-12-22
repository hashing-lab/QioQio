//! Pure-Rust GPUI native 3-layer Asset Space Explorer (`PrimaryMode::Assets`).
//!
//! Zero WebView/HTML: reads live local `Global`, `Project`, and `Session` `assets.db`
//! SQLite WAL + FTS5 stores directly via `qioqio-assets`, supports Card/List dual view,
//! native image/Markdown/attrs/link preview, drag-and-drop & file dialog import
//! (`ManagedBlob` copy or `ExternalRef` link), Composer chip insertion, and a strict
//! UI + Rust-enforced promotion gate blocking `Sensitivity::Secret` assets.

mod create_form;
mod detail_drawer;
mod edit_form;
mod graph_view;
mod link_form;
mod list_and_cards;

use gpui_kit::{ExternalPaths, Hsla, PathPromptOptions};
use qioqio_assets::{AssetKind, AssetScope, Sensitivity, StorageMode};

use super::*;
use crate::state::AssetViewMode;
use crate::state::app_state::assets::PendingLargeAssetImport;
use crate::ui::composer::attachments::format_file_size;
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
    let creating_open = assets_state.creating_asset_open;
    let multi_selected = if view_mode != AssetViewMode::Graph && store.is_asset_multi_select_active()
    {
        store.selected_visible_assets()
    } else {
        Vec::new()
    };
    let total_visible_items = assets_state.items.len();
    let is_dev_showcase = store.is_asset_showcase_active();
    let st_exit_demo = app_state.clone();
    let st_new = app_state.clone();
    let scope_dir = store.resolved_asset_dir(active_scope);
    let session_unavailable = active_scope == AssetScope::Session && scope_dir.is_none();
    let scope_dir_disp = scope_dir
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| tr(locale, "Unavailable for current thread/project", "当前会话或项目不可用").to_owned());

    let scope_selected_idx = match active_scope {
        AssetScope::Global => 0,
        AssetScope::Project => 1,
        AssetScope::Session => 2,
    };
    let view_selected_idx = match view_mode {
        AssetViewMode::Card => 0,
        AssetViewMode::List => 1,
        AssetViewMode::Graph => 2,
    };

    let st_scope = app_state.clone();
    let st_view = app_state.clone();
    let st_refresh = app_state.clone();
    let st_import = app_state.clone();
    let st_drop = app_state.clone();
    let st_reset = app_state.clone();
    let search_for_reset = search_input.clone();
    let drop_accent = pal.accent;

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
                let loc = s.store.active_locale();
                if s.store.assets.scope == AssetScope::Session
                    && s.store.resolved_asset_dir(AssetScope::Session).is_none()
                {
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
                let files: Vec<_> = dropped.into_iter().filter(|p| p.is_file()).collect();
                if files.is_empty() {
                    s.store.push_toast(
                        ToastLevel::Warning,
                        tr(
                            loc,
                            "Only files can be imported as assets (folders were skipped).",
                            "仅支持导入单个或多个文件（已忽略文件夹）。",
                        ),
                        None,
                    );
                    cx.notify();
                    return;
                }
                s.store.import_local_assets_with_large_file_guard(files);
                cx.notify();
            });
        })
        // 1. Top Bar (Navigation, Scope Switcher, Kind Filters, Search, View Toggle, Import)
        .child(
            v_flex()
                .w_full()
                .when(view_mode == AssetViewMode::Graph, |b| b.px_4().py_2().gap_1p5())
                .when(view_mode != AssetViewMode::Graph, |b| b.px_5().py_3().gap_2p5())
                .bg(pal.bg_surface)
                .border_b_1()
                .border_color(pal.border_subtle)
                // Row 1: Scope, view, actions (and inline compact search in Graph mode to maximize canvas height)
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
                                            _ => AssetViewMode::Graph,
                                        };
                                        st_view.update(cx, |s, cx| {
                                            s.store.set_assets_view_mode(mode);
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(
                                    action_button(
                                        "assets-new-btn",
                                        tr(locale, "New", "新建"),
                                        if creating_open {
                                            ControlTone::Secondary
                                        } else {
                                            ControlTone::Ghost
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Plus))
                                    .disabled(session_unavailable)
                                    .tooltip(tr(
                                        locale,
                                        "Create a structured Entity, Note, Snippet, or Document in this scope",
                                        "在当前作用域新建实体、笔记、代码片段或文档资产",
                                    ))
                                    .on_click(move |_, _, cx| {
                                        st_new.update(cx, |s, cx| {
                                            s.store.assets.creating_asset_open =
                                                !s.store.assets.creating_asset_open;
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
                                    .disabled(session_unavailable)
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
                                                    s.store.import_local_assets_with_large_file_guard(paths);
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
                                    .tooltip(format!(
                                        "{} · {scope_dir_disp}",
                                        tr(locale, "Refresh", "刷新"),
                                    ))
                                    .on_click(move |_, _, cx| {
                                        st_refresh.update(cx, |s, cx| {
                                            s.store.refresh_assets_snapshot();
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                        .when(view_mode == AssetViewMode::Graph, |row| {
                            let search_for_reset_g = search_for_reset.clone();
                            let st_reset_g = st_reset.clone();
                            row.child(
                                h_flex()
                                    .flex_1()
                                    .min_w(px(160.0))
                                    .max_w(px(280.0))
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .id("assets-search-input")
                                            .flex_1()
                                            .min_w(px(120.0))
                                            .child(with_input_edit_context_menu(
                                                Input::new(search_input).cleanable(true),
                                                search_input,
                                                app_state,
                                            ))
                                            .test_support(),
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
                                            search_for_reset_g
                                                .update(cx, |i, cx| i.set_value("", window, cx));
                                            st_reset_g.update(cx, |s, cx| {
                                                s.store.set_assets_kind_filter(None);
                                                s.store.set_assets_search_query("");
                                                s.store.set_assets_graph_state_filter(None);
                                                s.store.set_assets_graph_rel_filter(None);
                                                cx.notify();
                                            });
                                        }),
                                    ),
                            )
                        }),
                )
                // Row 2: Live FTS5 search input + Kind filter pills (Card & List views only)
                .when(view_mode != AssetViewMode::Graph, |bar| {
                    bar.child(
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
                                        s.store.set_assets_graph_state_filter(None);
                                        s.store.set_assets_graph_rel_filter(None);
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                })

        )
        // Optional Dev Panel sandbox banner (keeps live user stores untouched)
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
        // Optional inline asset creator card
        .when(creating_open && !session_unavailable, |col| {
            col.child(create_form::render_asset_create_form(
                app_state,
                active_scope,
                locale,
                palette,
                window,
                cx,
            ))
        })
        // Optional subtle notice when Session scope has no active thread directory
        .when(session_unavailable, |col| {
            col.child(
                div()
                    .mx_5()
                    .mt_3()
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
        // Multi-selection bulk action bar (appears when 2+ assets are selected via Ctrl/Shift click)
        .when(multi_selected.len() > 1, |col| {
            let count = multi_selected.len();
            let ids: Vec<String> = multi_selected.iter().map(|r| r.id.clone()).collect();
            let promotable_count = multi_selected
                .iter()
                .filter(|r| r.sensitivity != Sensitivity::Secret)
                .count();
            let target_promote_scope = match active_scope {
                AssetScope::Session => Some(AssetScope::Project),
                AssetScope::Project => Some(AssetScope::Global),
                AssetScope::Global => None,
            };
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
                    .mx_4()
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
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(pal.text_primary)
                                    .child(count_label),
                            )
                            .child(
                                div()
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .child(tr(
                                        locale,
                                        "Ctrl/Cmd toggle · Shift range · Esc clear",
                                        "Ctrl 切换 · Shift 连选 · Esc 取消",
                                    )),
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
                                    .tooltip(if disabled {
                                        tr(
                                            locale,
                                            "Secret assets stay in their current scope",
                                            "机密资产仅保留在当前作用域",
                                        )
                                    } else {
                                        promote_label
                                    })
                                    .when(!disabled, |btn| {
                                        btn.on_click(move |_, _, cx| {
                                            let ids = ids_promote.clone();
                                            st_bulk_promote.update(cx, |s, cx| {
                                                let _ = s.store.promote_assets_batch(
                                                    active_scope,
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
        // 2. Main Master-Detail Body
        .child(
            h_flex()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(if view_mode == AssetViewMode::Graph {
                    graph_view::render_assets_graph_view(app_state, palette, window, cx)
                } else {
                    list_and_cards::render_assets_collection(app_state, palette, window, cx)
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
        div()
            .id("assets-large-import-backdrop")
            .absolute()
            .inset_0()
            .bg(pal.modal_scrim())
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, _, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store.cancel_pending_large_asset_import();
                    cx.notify();
                });
            })
            .child(motion::animate_modal_card(
                v_flex()
                    .id("assets-large-import-modal")
                    .w(px(460.0))
                    .map(|surface| crate::ui::controls::style_dialog_panel(surface, palette))
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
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
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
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
