//! `Report` sub-tab of `RightDockTab::Research`: full-height rendered Markdown viewer for
//! `.qioqio/research/<session_id>/report.md` with `Copy Markdown`, `Export .md`,
//! `Maximize2` full-width reader toggle, and clickable `[n]` citation jumps.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px,
};

use crate::i18n::{Locale, tr};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::state::{AppState, ResearchPanelSnapshot};
use crate::theme::DesktopPalette;
use crate::ui::code_view::render_treesitter_code_card;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};
use crate::ui::messages_timeline::render_selectable_markdown_chunk_with_citations_and_paths;

pub(super) fn render_report_tab(
    app_state: &Entity<AppState>,
    snapshot: &ResearchPanelSnapshot,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let highlighter = store.highlighter.clone();
    let workdir = store.active_workdir();
    let known_sources = snapshot.sources.len();
    let report_md = snapshot.report_markdown.clone();
    let has_report = report_md.as_deref().is_some_and(|s| !s.trim().is_empty());

    let st_copy = app_state.clone();
    let st_export = app_state.clone();
    let st_expand = app_state.clone();
    let copy_body = report_md.clone().unwrap_or_default();
    let export_body = report_md.clone().unwrap_or_default();
    let export_dir = workdir
        .clone()
        .or_else(|| snapshot.research_dir.clone())
        .unwrap_or_else(std::env::temp_dir);

    let expand_tip = if expanded {
        tr(locale, "Return to split view (Esc)", "返回分栏（Esc）")
    } else {
        tr(locale, "Expand report reader", "全宽沉浸阅读")
    };

    v_flex()
        .id("research-report-root")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::FileText)
                                .size(palette.controls.icon_sm)
                                .text_color(palette.accent),
                        )
                        .child(
                            inline_label(
                                snapshot
                                    .report_path
                                    .as_deref()
                                    .and_then(|p| p.file_name())
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("report.md")
                                    .to_owned(),
                                palette.fonts.xs,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .truncate(),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            action_button(
                                "research-report-copy-btn",
                                tr(locale, "Copy Markdown", "复制 Markdown"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Copy))
                            .disabled(!has_report)
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_body.clone()));
                                st_copy.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        crate::domain::ToastLevel::Info,
                                        tr(locale, "Copied research report", "已复制研究报告"),
                                        None,
                                    );
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "research-report-export-btn",
                                tr(locale, "Export .md", "导出 .md"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::FolderOpen))
                            .disabled(!has_report)
                            .on_click(move |_, _, cx| {
                                let rx = cx.prompt_for_new_path(&export_dir, Some("research-report.md"));
                                let body = export_body.clone();
                                let weak = st_export.downgrade();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(dest))) = rx.await {
                                        let write_res = std::fs::write(&dest, &body);
                                        let _ = weak.update(cx, |s, cx| {
                                            match write_res {
                                                Ok(()) => s.store.push_toast(
                                                    crate::domain::ToastLevel::Success,
                                                    tr(locale, "Exported research report", "已导出研究报告"),
                                                    Some(dest.display().to_string()),
                                                ),
                                                Err(err) => s.store.push_toast(
                                                    crate::domain::ToastLevel::Error,
                                                    tr(locale, "Export failed", "导出失败"),
                                                    Some(err.to_string()),
                                                ),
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
                                "research-report-expand-btn",
                                if expanded {
                                    LucideIcon::Minimize2
                                } else {
                                    LucideIcon::Maximize2
                                },
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(expand_tip)
                            .tooltip(expand_tip)
                            .on_click(move |_, _, cx| {
                                st_expand.update(cx, |s, cx| {
                                    s.store.research_expanded = !s.store.research_expanded;
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child(
            v_flex()
                .id("research-report-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scrollbar()
                .px(px(if expanded { 40.0 } else { 18.0 }))
                .py_4()
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .when(expanded, |col| col.max_w(px(860.0)).mx_auto())
                        .gap_3p5()
                        .when(!has_report, |col| {
                            col.child(
                                v_flex()
                                    .p_4()
                                    .gap_1p5()
                                    .rounded_lg()
                                    .bg(palette.bg_surface)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        div()
                                            .text_size(palette.fonts.sm)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(tr(
                                                locale,
                                                "No deliverable report yet",
                                                "暂无研究报告",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Deep Research writes its deliverable report to .qioqio/research/<session_id>/report.md and hot-refreshes here across revision turns.",
                                                "深度研究会在 .qioqio/research/<session_id>/report.md 生成主报告，并在后续追问修订时自动热刷新。",
                                            )),
                                    ),
                            )
                        })
                        .when_some(report_md, |col, md| {
                            let segments = split_markdown_preserving_tables(&md);
                            let report_root = workdir.as_deref().map(|p| p.to_string_lossy().into_owned());
                            let ws_files = store.workspace_files.clone();
                            col.children(segments.into_iter().enumerate().map(|(idx, seg)| {
                                match seg {
                                    MarkdownSegment::Prose(chunk) => div()
                                        .id(("research-report-prose", idx))
                                        .w_full()
                                        .min_w_0()
                                        .child(render_selectable_markdown_chunk_with_citations_and_paths(
                                            app_state,
                                            &format!("research-report-md-{idx}"),
                                            chunk,
                                            known_sources,
                                            report_root.as_deref(),
                                            &ws_files,
                                            palette.fonts.body,
                                            palette.prose_body_fg(),
                                            gpui_kit::relative(1.58),
                                            palette,
                                            locale,
                                        ))
                                        .test_support()
                                        .into_any_element(),
                                    MarkdownSegment::CodeBlock { language, code } => {
                                        render_treesitter_code_card(
                                            app_state,
                                            &format!("research-report-code-{idx}"),
                                            &language,
                                            &code,
                                            &highlighter,
                                            palette,
                                            locale,
                                        )
                                    }
                                    MarkdownSegment::Image { alt, src } => {
                                        crate::ui::messages_timeline::inline_image::render_inline_image_card(
                                            app_state,
                                            format!("research-report-img-{idx}"),
                                            &alt,
                                            &src,
                                            None,
                                            460.0,
                                            320.0,
                                            palette,
                                            locale,
                                        )
                                    }
                                    MarkdownSegment::Table { .. } => div().into_any_element(),
                                }
                            }))
                        }),
                ),
        )
        .test_support()
}
